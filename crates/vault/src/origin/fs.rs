mod hash_cache;
mod rename;

use futures::StreamExt;
use std::path::{Component, Path, PathBuf};
use tokio::fs::{self, OpenOptions};
use tokio_util::io::ReaderStream;

use self::hash_cache::{SIDECAR_PREFIX, is_reserved_name};
use crate::{
    VaultResult,
    content_hash::ContentHasher,
    error::VaultError,
    fsutil::{TEMP_PREFIX, sync_parent_dir, temp_sibling},
    object::{META_SYMLINK, Metadata, Object, ObjectId, validate_name},
    origin::{ByteStream, Origin},
};

/// An [`crate::origin::Origin`] backed by a directory on disk, via `tokio::fs`. `ObjectId`s
/// are relative paths resolved against `root`.
///
/// # Content-hash sidecar cache
///
/// `get` and `list` report each file's SHA-256 in `Metadata::content_hash`, and `send` computes
/// it while bytes stream to disk. The hash is cached in a hidden sibling file named
/// `.nimbus-hash.<name>` (JSON `{"version":1,"key":"...","hash":"<64 hex>"}`), keyed to the
/// file's stat identity: on Unix device, inode, size, mtime and ctime (so an external edit that
/// keeps size and mtime still invalidates it through ctime); on Windows creation time, size and
/// mtime (so a replacement file is detected even with the same size and mtime); elsewhere size
/// and mtime, with the documented limitation that an external edit preserving both can leave
/// the cache trusted. An in-place edit preserving size and mtime on Windows is likewise a
/// documented limitation.
/// A missing or stale cache entry is recomputed lazily and recorded best effort.
///
/// Sidecar names are reserved case-insensitively (creating or renaming an object to one is
/// refused, using the same platform path components as resolution) and hidden from `list`, like
/// [`TEMP_PREFIX`] temp files. Sidecars are recognized by content, not by name alone: only a
/// small regular file holding exactly that JSON shape counts as cache. Anything else at a sidecar
/// name, such as a user file that predates the cache, is left untouched (never overwritten,
/// renamed over or removed); that file simply gets no cached hash and is hashed on every
/// `get`/`list`, though the name stays reserved and hidden. New sidecars are published with a
/// no-replace move, so a crash never leaves a half-written one behind.
/// Recognized sidecars are never followed as symlinks, are cleaned up on `delete`,
/// and follow a file across `rename`. A failed `send` leaves the old file and its sidecar
/// untouched, and a successful `send` replaces the sidecar with the hash of the bytes actually
/// written only if the destination still matches the post-rename file's identity and ctime
/// (Windows falls back to creation time + length + mtime, a weaker check since stable file
/// indices are not available there); a concurrent replacement or in-place edit in the fsync
/// window leaves the cache absent rather than storing a stale hash. On Unix, a narrow TOCTOU
/// window remains between `fs::rename` and the immediate post-rename stat: an in-place edit
/// preserving length and mtime during that single call could be captured into the new stamp.
/// Directory objects have no content hash and no sidecar.
///
/// # Examples
///
/// ```
/// use nimbus_vault::{
///     object::{Metadata, Object, ObjectId},
///     origin::{Origin, fs::OriginFileSystem},
/// };
///
/// # #[tokio::main]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let dir = tempfile::tempdir()?;
/// let origin = OriginFileSystem::new(dir.path().to_path_buf());
///
/// let mut file = Object::Leaf {
///     name: "notes.txt".to_string(),
///     id: ObjectId::from("notes.txt"),
///     meta: Metadata::new(),
/// };
/// origin.put(&mut file, &ObjectId::from("")).await?; // creates the file
/// assert!(dir.path().join("notes.txt").is_file());
///
/// let fetched = origin.get(&ObjectId::from("notes.txt")).await?;
/// assert!(matches!(fetched, Object::Leaf { .. }));
/// # Ok(())
/// # }
/// ```
///
/// Declaratively, via `[origin_config]` in a vault's TOML config:
///
/// ```toml
/// [origin_config]
/// type = "fs"
/// root = "/srv/data"
/// ```
pub struct OriginFileSystem {
    root: PathBuf,
}
impl OriginFileSystem {
    /// Builds an `OriginFileSystem` rooted at `root`; every `ObjectId` is resolved relative
    /// to it.
    pub fn new(root: PathBuf) -> Self {
        OriginFileSystem { root }
    }
    fn relative(id: &ObjectId) -> String {
        let id_str = id.to_string();
        id_str
            .strip_prefix('/')
            .unwrap_or(&id_str)
            .trim_end_matches('/')
            .to_string()
    }

    /// Whether `relative` has a sidecar-named component, using the same platform separator
    /// rules as [`Path::components`] (so `\` counts on Windows as well as `/`) and matching
    /// sidecar names case-insensitively.
    fn has_reserved_component(relative: &str) -> bool {
        Path::new(relative)
            .components()
            .any(|component| match component {
                Component::Normal(part) => part.to_str().is_some_and(is_reserved_name),
                _ => false,
            })
    }

    /// Resolves `id` to a path under `root`, refusing anything that would leave it: `..`
    /// segments, an absolute path (`//etc` once the leading `/` is stripped), or a NUL byte.
    /// Every operation goes through here, so a hostile id — from a daemon client, or from the
    /// remote side of a `pull` — can't name a file outside the vault.
    fn path(&self, id: &ObjectId) -> VaultResult<PathBuf> {
        let relative = Self::relative(id);
        let escapes = || VaultError::InvalidId(id.to_string());
        if relative.contains('\0') {
            return Err(escapes());
        }
        // Sidecar names are an internal cache, never vault objects. Refusing them by id stops
        // direct get/send/delete addressing of a cache entry through the origin.
        if Self::has_reserved_component(&relative) {
            return Err(VaultError::Reserved(format!(
                "names starting with {SIDECAR_PREFIX} are reserved for the fs hash cache"
            )));
        }
        for component in Path::new(&relative).components() {
            match component {
                Component::Normal(part) => {
                    #[cfg(windows)]
                    validate_windows_name(&part.to_string_lossy()).map_err(|_| escapes())?;
                    #[cfg(not(windows))]
                    let _ = part;
                }
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(escapes());
                }
            }
        }
        Ok(if relative.is_empty() {
            self.root.clone()
        } else {
            self.root.join(relative)
        })
    }

    /// Refuses `path` when resolving symlinks takes it outside `root`. [`Self::path`] only
    /// checks the id's text, so a symlink stored in the vault (`docs -> /etc`) would otherwise
    /// let `docs/passwd` be read, overwritten or deleted.
    ///
    /// With `follow_final` the operation goes *through* the last component (reading a file,
    /// listing a directory, creating something inside it), so the fully resolved path must
    /// stay inside. A dangling symlink there is refused: writing through it would create its
    /// target wherever it points. Without `follow_final` the operation acts on the entry
    /// itself (`get` describes a link, `delete` removes the link, `send` and `rename` replace
    /// it), so only its parent must resolve inside. Paths that don't exist yet are judged by
    /// their nearest existing ancestor.
    fn ensure_contained(&self, id: &ObjectId, path: &Path, follow_final: bool) -> VaultResult<()> {
        let escapes = || VaultError::InvalidId(id.to_string());
        // The root itself is inside by definition (its parent, checked below for entries,
        // isn't).
        if path == self.root {
            return Ok(());
        }
        // A missing root fails every operation with `NotFound` on its own.
        let Ok(root) = std::fs::canonicalize(&self.root) else {
            return Ok(());
        };
        let target = match follow_final {
            true => path,
            false => match path.parent() {
                Some(parent) => parent,
                None => return Ok(()),
            },
        };
        if follow_final
            && std::fs::symlink_metadata(target).is_ok_and(|m| m.file_type().is_symlink())
            && std::fs::canonicalize(target).is_err()
        {
            return Err(escapes());
        }
        let mut probe = target.to_path_buf();
        let resolved = loop {
            match std::fs::canonicalize(&probe) {
                Ok(resolved) => break resolved,
                Err(_) => match probe.parent() {
                    Some(parent) => probe = parent.to_path_buf(),
                    None => return Ok(()),
                },
            }
        };
        match resolved.starts_with(&root) {
            true => Ok(()),
            false => Err(escapes()),
        }
    }

    fn child_id(parent: &ObjectId, name: &str) -> ObjectId {
        let parent_relative = Self::relative(parent);
        if parent_relative.is_empty() {
            ObjectId::from(name)
        } else {
            ObjectId::from(format!("{parent_relative}/{name}"))
        }
    }

    /// Whether `to` is the very entry `from` names, rather than a different one: true only when
    /// both are the same kind (a directory in practice) and refer to one filesystem object. On
    /// macOS and Windows that is a case-only rename of a directory, where a case-insensitive
    /// lookup for the new spelling finds the source itself.
    ///
    /// Unix compares the inode. Windows has no stable file-identity API in `std`, so it
    /// resolves both paths: `GetFinalPathNameByHandleW`, behind `canonicalize`, reports the
    /// entry's on-disk spelling, so the two spellings come back equal.
    async fn same_entry(
        from: &Path,
        to: &Path,
        source: &std::fs::Metadata,
        existing: &std::fs::Metadata,
    ) -> bool {
        if from == to || source.is_dir() != existing.is_dir() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            source.dev() == existing.dev() && source.ino() == existing.ino()
        }
        #[cfg(not(unix))]
        {
            match (fs::canonicalize(from).await, fs::canonicalize(to).await) {
                (Ok(from), Ok(to)) => from == to,
                _ => false,
            }
        }
    }
}

#[async_trait::async_trait]
impl Origin for OriginFileSystem {
    async fn get(&self, id: &ObjectId) -> VaultResult<Object> {
        let path = self.path(id)?;
        self.ensure_contained(id, &path, false)?;
        let entry = fs::symlink_metadata(&path)
            .await
            .map_err(|_| VaultError::NotFound(id.to_string()))?;
        // A symlink is described by what it points at, except when that is outside the root
        // (or nowhere): then it is described as itself, a plain entry, so its target's size and
        // time don't leak and nothing treats it as a directory to walk into. Reading through it
        // is refused by `fetch`/`list`.
        let is_link = entry.file_type().is_symlink();
        let follow = !is_link || self.ensure_contained(id, &path, true).is_ok();
        let meta = match follow {
            true => fs::metadata(&path).await.unwrap_or(entry),
            false => entry,
        };
        let name = path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| id.to_string());
        let modified = meta
            .modified()
            .map(chrono::DateTime::<chrono::Utc>::from)
            .map_err(|_| VaultError::OriginError("Failed to get modified time".to_string()))?;
        // Only a followed regular file has readable contents to hash. An unfollowed symlink
        // (including one escaping the root) and a directory leave the hash unset.
        let content_hash = if !meta.is_dir() && follow && meta.is_file() {
            hash_cache::content_hash_for(&path, &meta).await
        } else {
            None
        };
        let mut metadata = Metadata {
            size: Some(meta.len()),
            content_type: None,
            modified: Some(modified),
            content_hash,
            extra: Default::default(),
        };
        // Record the link itself even when `get` above followed it: a move removing the source
        // must delete this entry without recursing into the target, which may be a sibling folder
        // outside the moved tree. See [`META_SYMLINK`].
        if is_link {
            metadata.add_extra(META_SYMLINK.to_string(), "true".to_string());
        }
        let object = match meta.is_dir() {
            true => Object::Branch {
                id: id.clone(),
                name,
                meta: metadata,
                children: None,
            },
            false => Object::Leaf {
                id: id.clone(),
                name,
                meta: metadata,
            },
        };

        Ok(object)
    }

    async fn list(&self, id: &ObjectId) -> VaultResult<Vec<Object>> {
        let path = self.path(id)?;
        self.ensure_contained(id, &path, true)?;
        let mut entries = fs::read_dir(&path)
            .await
            .map_err(|_| VaultError::NotFound(id.to_string()))?;

        let mut objects: Vec<Object> = Vec::new();

        while let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|_| VaultError::OriginError("Failed to read directory entry".to_string()))?
        {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with(TEMP_PREFIX) || is_reserved_name(&name) {
                continue;
            }
            let child_id = Self::child_id(id, &name);
            objects.push(self.get(&child_id).await?);
        }
        Ok(objects)
    }

    async fn fetch(&self, id: &ObjectId) -> VaultResult<ByteStream> {
        let path = self.path(id)?;
        self.ensure_contained(id, &path, true)?;
        let file = fs::OpenOptions::new()
            .read(true)
            .open(&path)
            .await
            .map_err(|_| VaultError::NotFound(id.to_string()))?;
        let stream = ReaderStream::new(file).map(|chunk| {
            chunk.map_err(|e| VaultError::OriginError(format!("Failed to read file: {}", e)))
        });
        Ok(Box::pin(stream))
    }

    async fn put(&self, object: &mut Object, destination: &ObjectId) -> VaultResult<Object> {
        // The name is the one part of a `put` the caller doesn't get checked by `path`: refuse
        // `../x`, `/abs` and `a/b` before joining, or the object lands outside `destination`.
        let name = object.get_name();
        validate_name(&name)?;
        #[cfg(windows)]
        validate_windows_name(&name)?;
        if is_reserved_name(&name) {
            return Err(VaultError::Reserved(format!(
                "names starting with {SIDECAR_PREFIX} are reserved for the fs hash cache"
            )));
        }
        let parent_path = self.path(destination)?;
        let path = parent_path.join(&name);
        let new_id = Self::child_id(destination, &name);
        self.ensure_contained(destination, &parent_path, true)?;
        self.ensure_contained(&new_id, &path, true)?;
        let _ = object.with_id(new_id);

        match object {
            Object::Branch { .. } => {
                fs::create_dir_all(&path).await.map_err(|e| {
                    VaultError::OriginError(format!("Failed to create directory: {}", e))
                })?;
            }
            Object::Leaf { .. } => {
                // Create the file if missing, but never truncate an existing one: contents are
                // replaced atomically by `send`, so an overwrite must keep serving the old
                // bytes until the new ones are renamed into place.
                OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .open(&path)
                    .await
                    .map_err(|e| {
                        VaultError::OriginError(format!("Failed to create file: {}", e))
                    })?;
            }
            Object::Root { .. } => Err(VaultError::OriginError(
                "Cannot put root object".to_string(),
            ))?,
        }
        // `put` never writes payload bytes, so the returned object must not claim a content
        // hash from the caller's input: a leaf created here is empty until `send` replaces it,
        // and `get` computes the actual hash lazily.
        let mut stored = object.clone();
        if let Object::Leaf { meta, .. } | Object::Branch { meta, .. } = &mut stored {
            meta.content_hash = None;
        }
        Ok(stored)
    }

    async fn send(&self, object: &Object, mut payload: ByteStream) -> VaultResult<()> {
        use tokio::io::AsyncWriteExt;
        let id = object.get_id();
        let path = self.path(&id)?;
        self.ensure_contained(&id, &path, false)?;
        let tmp_path = temp_sibling(&path)?;

        // Write into a sibling temp file and only `rename` it over the destination once every
        // byte is durably on disk. `rename` within one directory is atomic, so readers see
        // either the old contents or the complete new contents — never a truncated or partial
        // file, even if the stream errors or the process dies mid-transfer.
        // The hash is computed from the bytes as they stream to disk, not taken from the
        // object's metadata: the actual written payload is authoritative, and the whole file
        // is never buffered.
        let mut hasher = ContentHasher::new();
        let write = async {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_path)
                .await
                .map_err(|e| {
                    VaultError::OriginError(format!("Failed to open temp file for writing: {}", e))
                })?;

            // Keep the destination's permissions when overwriting an existing file.
            if let Ok(existing) = fs::metadata(&path).await {
                let _ = file.set_permissions(existing.permissions()).await;
            }

            while let Some(chunk) = payload.next().await {
                let bytes = chunk?;
                hasher.update(&bytes);
                file.write_all(&bytes).await.map_err(|e| {
                    VaultError::OriginError(format!("Failed to write to file: {}", e))
                })?;
            }

            // `tokio::fs::File` buffers internally; flush it, then fsync so the data is on disk
            // before the rename makes it visible.
            file.flush()
                .await
                .map_err(|e| VaultError::OriginError(format!("Failed to flush file: {}", e)))?;
            let file = file.into_std().await;
            // A copy takes its source's modification time (see `Origin::send`), which is what
            // lets the next push/pull recognise it as identical instead of re-sending it.
            if let Some(modified) = object.get_meta().and_then(|meta| meta.modified) {
                file.set_modified(modified.into()).map_err(|e| {
                    VaultError::OriginError(format!("Failed to set modification time: {}", e))
                })?;
            }
            file.sync_all()
                .map_err(|e| VaultError::OriginError(format!("Failed to sync file: {}", e)))?;
            // Capture this file's identity while its handle is still open, before the rename.
            // The rename itself updates ctime on Unix, so the publish stamp is re-captured from
            // the destination immediately after it; this pre-rename stamp validates that the
            // destination still refers to the same file at that point.
            let temp_stamp = hash_cache::stamp_of(&file.metadata().map_err(|e| {
                VaultError::OriginError(format!("Failed to read temp file metadata: {}", e))
            })?);
            drop(file);

            fs::rename(&tmp_path, &path).await.map_err(|e| {
                VaultError::OriginError(format!("Failed to move file into place: {}", e))
            })?;
            // If another writer replaced the destination before this stat, leave the stamp
            // absent: publishing the streamed hash under the replacement's stat would be stale.
            let stamp = match fs::metadata(&path).await {
                Ok(meta) if temp_stamp.same_file(&meta) => Some(hash_cache::stamp_of(&meta)),
                _ => None,
            };
            Ok::<_, VaultError>(stamp)
        };

        let stamp = match write.await {
            Ok(stamp) => stamp,
            Err(e) => {
                let _ = fs::remove_file(&tmp_path).await;
                return Err(e);
            }
        };

        // Persist the rename itself (the directory entry).
        let path_for_sync = path.clone();
        tokio::task::spawn_blocking(move || sync_parent_dir(&path_for_sync))
            .await
            .map_err(|e| VaultError::OriginError(format!("Failed to sync directory: {e}")))?;
        // Only after the new contents are in place and durable do we replace the cache entry;
        // a failed send above never reaches this, so the old object and its hash stay valid.
        hash_cache::record_hash(&path, stamp, &hasher.finish()).await;

        Ok(())
    }

    fn local_root(&self, id: &ObjectId) -> VaultResult<Option<PathBuf>> {
        let path = self.path(id)?;
        self.ensure_contained(id, &path, true)?;
        let canonical = std::fs::canonicalize(&path).map_err(|error| {
            VaultError::OriginError(format!(
                "Couldn't resolve local vault root '{id}' on disk: {error}"
            ))
        })?;
        Ok(Some(canonical))
    }

    async fn local_path(&self, id: &ObjectId, follow_final: bool) -> VaultResult<Option<PathBuf>> {
        let path = self.path(id)?;
        let follow_final = follow_final || path == self.root;
        self.ensure_contained(id, &path, follow_final)?;
        let (canonical, name) = match path.parent().zip(path.file_name()) {
            Some((parent, name)) if !follow_final => (parent, Some(name)),
            _ => (path.as_path(), None),
        };
        let mut canonical = fs::canonicalize(canonical).await.map_err(|error| {
            VaultError::OriginError(format!("Couldn't resolve '{id}' on disk: {error}"))
        })?;
        if let Some(name) = name {
            canonical.push(name);
        }
        Ok(Some(canonical))
    }

    async fn rename(
        &self,
        id: &ObjectId,
        new_parent: &ObjectId,
        new_name: &str,
    ) -> VaultResult<Object> {
        self.rename_entry(id, new_parent, new_name, true).await
    }

    async fn rename_no_replace(
        &self,
        id: &ObjectId,
        new_parent: &ObjectId,
        new_name: &str,
    ) -> VaultResult<Object> {
        self.rename_entry(id, new_parent, new_name, false).await
    }

    async fn delete(&self, id: &ObjectId) -> VaultResult<()> {
        let path = self.path(id)?;
        self.ensure_contained(id, &path, false)?;

        // Inspect the entry itself rather than what a symlink points at: deleting a link must
        // always remove only the link, never recurse into or remove its target. This also lets a
        // dangling link be deleted instead of answering `NotFound`.
        let entry = fs::symlink_metadata(&path)
            .await
            .map_err(|_| VaultError::NotFound(id.to_string()))?;
        let removed = if entry.file_type().is_symlink() {
            remove_symlink(&path).await
        } else if entry.is_dir() {
            fs::remove_dir_all(&path).await
        } else {
            fs::remove_file(&path).await
        };
        removed.map_err(|e| VaultError::OriginError(format!("Failed to remove: {e}")))?;
        // Nested sidecars went with a directory; clear a stray one for this entry's own name.
        hash_cache::remove_sidecar(&path).await;
        Ok(())
    }
}

impl OriginFileSystem {
    async fn rename_entry(
        &self,
        id: &ObjectId,
        new_parent: &ObjectId,
        new_name: &str,
        replace: bool,
    ) -> VaultResult<Object> {
        validate_name(new_name)?;
        #[cfg(windows)]
        validate_windows_name(new_name)?;
        if is_reserved_name(new_name) {
            return Err(VaultError::Reserved(format!(
                "names starting with {SIDECAR_PREFIX} are reserved for the fs hash cache"
            )));
        }
        let from = self.path(id)?;
        let to = self.path(new_parent)?.join(new_name);
        self.ensure_contained(id, &from, false)?;
        self.ensure_contained(new_parent, &to, false)?;
        if from == self.root {
            return Err(VaultError::OriginError(
                "Cannot rename the vault root".into(),
            ));
        }
        if to.starts_with(&from) {
            return Err(VaultError::OriginError(format!(
                "Cannot move '{id}' into itself"
            )));
        }
        let source = fs::symlink_metadata(&from)
            .await
            .map_err(|_| VaultError::NotFound(id.to_string()))?;
        // A case-only rename on a case-insensitive filesystem (macOS, Windows) finds the source
        // itself at `to`. That is not a clash: only a genuinely different entry there is refused.
        if replace
            && let Ok(existing) = fs::symlink_metadata(&to).await
            && (existing.is_dir() || source.is_dir())
            && !Self::same_entry(&from, &to, &source, &existing).await
        {
            return Err(VaultError::OriginError(format!(
                "'{}' already exists",
                to.display()
            )));
        }

        // Remember the source's cached content hash before the rename moves its inode (and
        // updates its ctime on Unix), then re-key it at the destination afterwards.
        let cached_hash = if source.is_dir() {
            None
        } else {
            match std::fs::metadata(&from) {
                Ok(followed) => hash_cache::cached_hash_before_rename(&from, &followed).await,
                Err(_) => None,
            }
        };
        // Don't emulate no-replace with a stat followed by a replacing rename. Another
        // writer can create the destination between those two operations.
        let result = if replace {
            fs::rename(&from, &to).await
        } else {
            rename::no_replace(from.clone(), to.clone()).await
        };
        match result {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(VaultError::OriginError(format!(
                    "'{}' already exists",
                    to.display()
                )));
            }
            // A filesystem or platform that can't perform the requested native move (a
            // mount inside the vault, an unsupported rename flag, or a platform without a
            // no-replace syscall) lets the caller fall back to copy-then-delete instead of
            // aborting the whole rename.
            Err(e) if is_unsupported_rename_error(&e, replace) => {
                return Err(VaultError::Unsupported(format!("rename: {e}")));
            }
            Err(e) => {
                return Err(VaultError::OriginError(format!("Failed to rename: {e}")));
            }
        }
        // A rename updates ctime on Unix, so re-capture the destination's stamp now (before the
        // directory fsync) while confirming it is still the file whose cached hash we hold. If
        // something replaced it, drop the cached hash and only clear stale sidecars.
        let cached_hash = match cached_hash {
            Some((stamp, hash)) => match fs::metadata(&to).await {
                Ok(meta) if stamp.same_file(&meta) => Some((hash_cache::stamp_of(&meta), hash)),
                _ => None,
            },
            None => None,
        };
        let from_sync = from.clone();
        let to_sync = to.clone();
        tokio::task::spawn_blocking(move || {
            sync_parent_dir(&to_sync);
            sync_parent_dir(&from_sync);
        })
        .await
        .map_err(|e| VaultError::OriginError(format!("Failed to sync directory: {e}")))?;
        if !source.is_dir() {
            hash_cache::finish_rename(&from, &to, cached_hash).await;
        }

        self.get(&Self::child_id(new_parent, new_name)).await
    }
}

/// Whether a native move error means this filesystem or platform can't perform it, rather
/// than an actual failure: a move across filesystems, or a no-replace rename the OS/kernel
/// doesn't support (for example an old kernel, an unsupported filesystem such as some NFS/FUSE
/// mounts returning `EINVAL` for `RENAME_NOREPLACE`, or a platform without the syscall).
/// `EINVAL` is only classified here for the no-replace syscall path: for a normal replacing
/// rename it can mean an invalid path and must stay an origin error. Callers fall back to
/// copy-then-delete on [`VaultError::Unsupported`].
fn is_unsupported_rename_error(error: &std::io::Error, replace: bool) -> bool {
    use std::io::ErrorKind;
    if matches!(
        error.kind(),
        ErrorKind::CrossesDevices | ErrorKind::Unsupported
    ) {
        return true;
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        if !replace && error.kind() == ErrorKind::InvalidInput {
            return true;
        }
        if let Some(code) = error.raw_os_error() {
            let errno = rustix::io::Errno::from_raw_os_error(code);
            if errno == rustix::io::Errno::NOSYS
                || errno == rustix::io::Errno::OPNOTSUPP
                || errno == rustix::io::Errno::NOTSUP
            {
                return true;
            }
        }
    }
    let _ = replace;
    false
}

/// Removes the symlink entry at `path` without touching its target. On Unix a symlink is always
/// unlinked with `remove_file`, whether it points at a file, a directory or nowhere. Windows
/// distinguishes file and directory links, so it needs `remove_dir` for a directory link. That
/// choice comes from the link's own type in `symlink_metadata`, not from following it, so a
/// dangling directory link is still removed with `remove_dir` instead of failing as a file.
async fn remove_symlink(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTypeExt;
        let entry = fs::symlink_metadata(path).await?;
        if entry.file_type().is_symlink_dir() {
            return fs::remove_dir(path).await;
        }
    }
    fs::remove_file(path).await
}

/// Win32 interprets some basenames as devices even with an extension, and `:` can
/// select an NTFS alternate data stream rather than naming a separate file.
#[cfg(any(windows, test))]
fn validate_windows_name(name: &str) -> VaultResult<()> {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ');
    let stem = stem.to_ascii_uppercase();
    let device = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        });
    if device
        || name.ends_with(['.', ' '])
        || name.contains([':', '*', '?', '"', '<', '>', '|'])
        || name.chars().any(|c| c <= '\u{1f}')
    {
        return Err(VaultError::InvalidName(name.to_owned()));
    }
    Ok(())
}

#[cfg(test)]
#[path = "tests/fs.rs"]
mod tests;
