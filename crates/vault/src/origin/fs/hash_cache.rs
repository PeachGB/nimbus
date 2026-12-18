//! Hidden sidecar cache of file content hashes for [`super::OriginFileSystem`].
//!
//! Each file may have a sibling `.nimbus-hash.<name>` JSON file holding a stat key and the
//! SHA-256 of the file's bytes. The stat key includes Unix device/inode/size/mtime/ctime,
//! Windows creation time/size/mtime, or size/mtime where neither identity is available, so an
//! external edit invalidates the cache even when the edit restored the original size and
//! modification time: on Unix the ctime still changes and on Windows a replacement file gets a
//! new creation time. On platforms without either, or for an in-place edit preserving size and
//! modification time on Windows, the cache can stay trusted — the cache is an optimization,
//! never a correctness guarantee there. The sidecars are hidden from listings and reserved;
//! they are cache only and can be deleted at any time. An entry at a sidecar name that is not a
//! recognizable nimbus sidecar is a user file and is left untouched (never overwritten, renamed
//! over or removed): it simply gets no cached hash, so the file is hashed on every `get`/`list`,
//! while the name stays reserved and hidden.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use tokio::fs;
use tokio::io::AsyncReadExt;

use crate::{
    VaultResult,
    content_hash::{self, ContentHasher},
    error::VaultError,
    fsutil::temp_sibling,
};

/// Prefix of the sibling files that cache a file's content hash. Names starting with it are
/// hidden from listings and reserved by the fs origin.
pub(super) const SIDECAR_PREFIX: &str = ".nimbus-hash.";

/// Format version of the sidecar JSON.
const SIDECAR_VERSION: u32 = 1;

/// Size cap for a sidecar file. Our JSON is a couple hundred bytes, so anything larger is not
/// ours and is rejected before it is read into memory.
const MAX_SIDECAR_BYTES: usize = 4096;

/// `deny_unknown_fields` is part of the recognition signature: a JSON object with extra keys is
/// not a sidecar we wrote, so it must never be treated as ours or overwritten.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Sidecar {
    version: u32,
    key: String,
    hash: String,
}

/// What sits at a sidecar path, used to decide whether it is safe to trust, replace or remove.
#[derive(Debug)]
pub(super) enum SidecarEntry {
    /// Nothing exists at the sidecar path.
    Absent,
    /// A regular file whose content matches our sidecar JSON shape (any `version`).
    Ours(Sidecar),
    /// Anything else: an unreadable/unknown stat, a non-regular file (symlink, directory, …),
    /// an oversize file, or content that does not parse as our JSON shape. Never touch it.
    Foreign,
}

/// Classifies the entry at `sidecar`.
///
/// Recognition is by content shape, not by the name alone: only a small regular file that parses
/// as [`Sidecar`] (no unknown fields; any format version) can be ours. A user file that happens
/// to be called `.nimbus-hash.<name>` — or anything else at that path — is
/// [`SidecarEntry::Foreign`], and callers never rewrite, rename over or unlink it. Unknown stat
/// or read errors and non-regular files (a symlink could point outside the vault) are foreign
/// too: when in doubt, leave it alone. A foreign entry gets no cached hash, so the file is
/// hashed on every `get`/`list`, while the sidecar name stays reserved and hidden.
pub(super) async fn inspect_sidecar(sidecar: &Path) -> SidecarEntry {
    let meta = match fs::symlink_metadata(sidecar).await {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return SidecarEntry::Absent,
        Err(_) => return SidecarEntry::Foreign,
    };
    if !meta.file_type().is_file() || meta.len() > MAX_SIDECAR_BYTES as u64 {
        return SidecarEntry::Foreign;
    }
    let Ok(file) = open_sidecar_for_inspection(sidecar).await else {
        return SidecarEntry::Foreign;
    };
    // The lstat above and this open are separate steps: re-check the handle we actually got, so
    // an entry swapped in between (a symlink, a FIFO, a directory) is still foreign.
    if !file.metadata().await.is_ok_and(|meta| meta.is_file()) {
        return SidecarEntry::Foreign;
    }
    // Cap the read as well in case the file grew between the stat and the open.
    let mut bytes = Vec::new();
    if file
        .take(MAX_SIDECAR_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .is_err()
        || bytes.len() > MAX_SIDECAR_BYTES
    {
        return SidecarEntry::Foreign;
    }
    match serde_json::from_slice::<Sidecar>(&bytes) {
        Ok(sidecar) => SidecarEntry::Ours(sidecar),
        Err(_) => SidecarEntry::Foreign,
    }
}

/// Whether `name` is reserved for a content-hash sidecar. Matched ASCII case-insensitively so
/// `.NIMBUS-HASH.a` is reserved and hidden on every platform, including case-insensitive
/// filesystems where it would be the same directory entry as `.nimbus-hash.a`.
pub(super) fn is_reserved_name(name: &str) -> bool {
    name.len() >= SIDECAR_PREFIX.len()
        && name.as_bytes()[..SIDECAR_PREFIX.len()].eq_ignore_ascii_case(SIDECAR_PREFIX.as_bytes())
}

/// The identity and write-time metadata of a file, used to make sure a cache entry is published
/// only while the destination still refers to the exact file this operation wrote.
///
/// Captured *after* a rename (rename updates ctime on Unix) and checked again at publish time.
/// On Unix this includes ctime, so an in-place edit that preserves length and mtime still fails
/// the check. On Windows there is no stable file index in the supported MSRV's std API, so the
/// fallback identity is creation time combined with length and mtime — a weaker check that can
/// miss a same-size/same-mtime in-place edit or two files created in the same clock tick.
#[derive(Clone, Debug)]
pub(super) struct FileStamp {
    identity: FileIdentity,
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    ctime: (i64, i64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FileIdentity {
    #[cfg(unix)]
    Unix { dev: u64, ino: u64 },
    #[cfg(windows)]
    Windows { creation_time: u64 },
    #[cfg(not(any(unix, windows)))]
    Other,
}

/// Captures a [`FileStamp`] from `meta` (for example the destination's metadata immediately
/// after the rename into place).
pub(super) fn stamp_of(meta: &std::fs::Metadata) -> FileStamp {
    let identity = {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            FileIdentity::Unix {
                dev: meta.dev(),
                ino: meta.ino(),
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt as _;
            // Creation time survives a rename and is the best stable identity available in
            // this MSRV's std. It is weaker than Unix's device+inode: two quickly created files
            // can share a tick, so calls that need a stamp also compare length and mtime.
            FileIdentity::Windows {
                creation_time: meta.creation_time(),
            }
        }
        #[cfg(not(any(unix, windows)))]
        {
            FileIdentity::Other
        }
    };
    #[cfg(unix)]
    let ctime = {
        use std::os::unix::fs::MetadataExt as _;
        (meta.ctime(), meta.ctime_nsec())
    };
    FileStamp {
        identity,
        len: meta.len(),
        modified: meta.modified().ok(),
        #[cfg(unix)]
        ctime,
    }
}

impl FileStamp {
    /// Whether `meta` still describes the same file with the same timing as when this stamp was
    /// captured. On Unix ctime is checked, so an in-place edit that restored size and mtime
    /// still invalidates the stamp.
    fn matches(&self, meta: &std::fs::Metadata) -> bool {
        let current = stamp_of(meta);
        let same_basics = self.identity == current.identity
            && self.len == current.len
            && self.modified == current.modified;
        #[cfg(unix)]
        {
            same_basics && self.ctime == current.ctime
        }
        #[cfg(not(unix))]
        {
            same_basics
        }
    }

    /// Whether `meta` still refers to the same file, ignoring ctime because the rename itself
    /// updates ctime. Used to validate the post-rename stat before making a stamp from it.
    pub(super) fn same_file(&self, meta: &std::fs::Metadata) -> bool {
        let current = stamp_of(meta);
        self.identity == current.identity
            && self.len == current.len
            && self.modified == current.modified
    }
}

/// The sibling sidecar path for the file at `path`, or `None` for a path with no file name.
fn sidecar_path(path: &Path) -> Option<PathBuf> {
    let parent = path.parent()?;
    let name = path.file_name()?.to_string_lossy();
    Some(parent.join(format!("{SIDECAR_PREFIX}{name}")))
}

/// A stable key for `meta` that changes when the file is edited externally.
fn cache_key(meta: &std::fs::Metadata) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        // ctime is not editable from userspace, so it catches an external write even after the
        // writer restores size and mtime (the gap-doc case). inode+dev catch replacement files.
        format!(
            "v1:unix:{}:{}:{}:{}:{}:{}:{}",
            meta.dev(),
            meta.ino(),
            meta.len(),
            meta.mtime(),
            meta.mtime_nsec(),
            meta.ctime(),
            meta.ctime_nsec()
        )
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        // Creation time distinguishes a replaced file even when it happens to have the same
        // length and modification time. An in-place edit preserving length and mtime remains
        // the documented optimization limitation.
        windows_cache_key(meta.len(), &modified_key(meta), meta.creation_time())
    }
    #[cfg(not(any(unix, windows)))]
    {
        // Platforms with neither Unix stat identity nor Windows creation time: preserving
        // both size and modified time across an external edit is a documented cache limitation.
        portable_cache_key(meta.len(), &modified_key(meta))
    }
}

/// The modification-time part of a cache key that survives `Metadata` comparisons.
#[cfg(any(windows, not(unix)))]
fn modified_key(meta: &std::fs::Metadata) -> String {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| format!("{}:{}", duration.as_secs(), duration.subsec_nanos()))
        .unwrap_or_default()
}

/// Cache-key fingerprint for Windows, including creation time so a same-size/same-mtime
/// replacement is invalidated. Kept separate so its behavior is testable on every host.
#[cfg(any(windows, test))]
pub(super) fn windows_cache_key(len: u64, modified: &str, creation_time: u64) -> String {
    format!("v1:windows:{len}:{modified}:{creation_time}")
}

/// Cache-key fingerprint for platforms lacking Unix stat identity and Windows creation time.
#[cfg(any(not(any(unix, windows)), test))]
pub(super) fn portable_cache_key(len: u64, modified: &str) -> String {
    format!("v1:portable:{len}:{modified}")
}

/// Opens `sidecar` read-only for [`inspect_sidecar`]. On Linux and macOS it refuses a final
/// symlink (`O_NOFOLLOW`) and doesn't block on a FIFO (`O_NONBLOCK`), so an entry swapped in
/// after the lstat can neither redirect the read outside the vault nor hang a blocking thread.
async fn open_sidecar_for_inspection(sidecar: &Path) -> std::io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::fs::OFlags;
        options.custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32);
    }
    options.open(sidecar).await
}

/// Reads and validates a sidecar for the file at `path` whose current metadata is `meta`.
/// Missing, foreign, corrupt or stale sidecars return `None`.
async fn cached_hash(path: &Path, meta: &std::fs::Metadata) -> Option<String> {
    let sidecar = sidecar_path(path)?;
    let SidecarEntry::Ours(parsed) = inspect_sidecar(&sidecar).await else {
        return None;
    };
    if parsed.version != SIDECAR_VERSION || parsed.key != cache_key(meta) {
        return None;
    }
    content_hash::normalize(&parsed.hash)
}

/// Wraps a sidecar I/O or encoding failure in the origin's error type with `context`.
fn sidecar_error(context: &str, error: impl std::fmt::Display) -> VaultError {
    VaultError::OriginError(format!("{context}: {error}"))
}

/// Why [`write_temp_sidecar`] failed, which decides whether the temp path is ours to clean up.
enum TempWrite {
    /// `create_new` failed, so whatever is at the temp path (if anything) is not ours.
    NotCreated(VaultError),
    /// We created the temp file but could not finish writing it.
    Partial(VaultError),
}

/// Writes the finished sidecar into a hidden temp sibling, which the caller later moves into
/// place. The temp name is unique and created exclusively, so nothing else is ever truncated.
async fn write_temp_sidecar(tmp: &Path, body: &[u8]) -> Result<(), TempWrite> {
    use tokio::io::AsyncWriteExt as _;
    const CONTEXT: &str = "Failed to write hash sidecar";
    let error = |e| sidecar_error(CONTEXT, e);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(tmp)
        .await
        .map_err(|e| TempWrite::NotCreated(error(e)))?;
    file.write_all(body)
        .await
        .map_err(|e| TempWrite::Partial(error(e)))?;
    file.flush().await.map_err(|e| TempWrite::Partial(error(e)))
}

/// Moves the finished temp file to `sidecar` without ever replacing whatever is there.
///
/// The primary move is the platform's atomic no-replace rename (`renameat2(RENAME_NOREPLACE)` /
/// `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING`). Some filesystems reject that flag (e.g.
/// certain FUSE or network mounts), and other platforms have no such call, so a hard link is the
/// fallback: it also fails with `AlreadyExists` instead of replacing. Both publish the complete
/// file in one step, so a crash never leaves a half-written entry at the reserved name, which
/// would otherwise look foreign forever and disable caching for that file. When neither works,
/// the error is returned and the file simply stays uncached. `AlreadyExists` means an entry
/// (foreign, or a concurrent writer's) appeared after the caller inspected the path.
pub(super) async fn place_sidecar(tmp: &Path, sidecar: &Path) -> std::io::Result<()> {
    match super::rename::no_replace(tmp.to_path_buf(), sidecar.to_path_buf()).await {
        Err(error) if needs_link_fallback(&error) => fs::hard_link(tmp, sidecar).await,
        placed => placed,
    }
}

/// Whether a failed no-replace rename should be retried as a hard link. `AlreadyExists` is a
/// definitive "something is there, leave it alone"; anything else means the rename itself was
/// unavailable or refused on this filesystem.
pub(super) fn needs_link_fallback(error: &std::io::Error) -> bool {
    error.kind() != std::io::ErrorKind::AlreadyExists
}

/// Writes a sidecar for `path`, keyed to `meta`. Best effort: the caller treats sidecar
/// persistence as cache. An entry at the sidecar path that is not recognizably ours is left
/// untouched and gets no cache entry; an existing own sidecar is removed and the new one is
/// placed with a no-replace move (see [`place_sidecar`]), so a concurrent writer or a foreign
/// file appearing meanwhile is never clobbered.
async fn write_sidecar(path: &Path, meta: &std::fs::Metadata, hash: &str) -> VaultResult<()> {
    let sidecar = sidecar_path(path)
        .ok_or_else(|| VaultError::OriginError("file has no sidecar path".to_string()))?;
    match inspect_sidecar(&sidecar).await {
        SidecarEntry::Foreign => return Ok(()),
        // Already classified as ours; the inspect-then-unlink window is the one documented on
        // `remove_sidecar_at`.
        SidecarEntry::Ours(_) => {
            let _ = fs::remove_file(&sidecar).await;
        }
        SidecarEntry::Absent => {}
    }
    let body = serde_json::to_vec(&Sidecar {
        version: SIDECAR_VERSION,
        key: cache_key(meta),
        hash: hash.to_string(),
    })
    .map_err(|e| sidecar_error("Failed to encode hash sidecar", e))?;
    let tmp =
        temp_sibling(&sidecar).map_err(|e| sidecar_error("Failed to prepare hash sidecar", e))?;

    // Only a temp file this call created is ever removed: if `create_new` itself failed, the
    // name may belong to someone else (a stale temp from another process) and is left alone.
    let written = write_temp_sidecar(&tmp, &body).await;
    let result = match written {
        Ok(()) => match place_sidecar(&tmp, &sidecar).await {
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            placed => placed.map_err(|e| sidecar_error("Failed to place hash sidecar", e)),
        },
        Err(TempWrite::NotCreated(error)) => return Err(error),
        Err(TempWrite::Partial(error)) => Err(error),
    };
    // Our temp sibling: gone after a rename, still there after a link or a failed write.
    let _ = fs::remove_file(&tmp).await;
    result
}

/// Removes `sidecar` only when it is recognizably ours; foreign and absent entries are left
/// alone. A file swapped in between the inspection and the unlink is the narrow residual TOCTOU
/// window inherent in path-based cleanup (the same window as any check-then-unlink).
async fn remove_sidecar_at(sidecar: &Path) {
    if let SidecarEntry::Ours(_) = inspect_sidecar(sidecar).await {
        let _ = fs::remove_file(sidecar).await;
    }
}

/// Removes the sidecar for `path` only if it is ours, ignoring "not found" and other cache
/// cleanup errors. A foreign user file at the sidecar name is never unlinked.
pub(super) async fn remove_sidecar(path: &Path) {
    if let Some(sidecar) = sidecar_path(path) {
        remove_sidecar_at(&sidecar).await;
    }
}

/// Streams `path` through SHA-256 without buffering the whole file.
async fn hash_file(path: &Path) -> VaultResult<String> {
    let mut file = fs::File::open(path)
        .await
        .map_err(|e| VaultError::OriginError(format!("Failed to read file for hashing: {e}")))?;
    let mut hasher = ContentHasher::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).await.map_err(|e| {
            VaultError::OriginError(format!("Failed to read file for hashing: {e}"))
        })?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finish())
}

/// Returns the content hash for `path` with current `meta`, serving a valid cached sidecar when
/// present and otherwise hashing the file lazily. A file that keeps changing while it is hashed
/// is not cached.
pub(super) async fn content_hash_for(path: &Path, meta: &std::fs::Metadata) -> Option<String> {
    let mut meta = meta.clone();
    for attempt in 0..3 {
        if attempt > 0 {
            meta = match fs::metadata(path).await {
                Ok(meta) => meta,
                Err(_) => return None,
            };
        }
        if let Some(hash) = cached_hash(path, &meta).await {
            return Some(hash);
        }
        let hash = match hash_file(path).await {
            Ok(hash) => hash,
            Err(_) => return None,
        };
        let after = match fs::metadata(path).await {
            Ok(after) => after,
            Err(_) => return None,
        };
        if cache_key(&after) != cache_key(&meta) {
            meta = after;
            continue;
        }
        // Best effort: a cache write failure doesn't lose the freshly computed answer.
        let _ = write_sidecar(path, &after, &hash).await;
        return Some(hash);
    }
    None
}

/// Publishes `hash` at `path` only when the file there is still the one `stamp` describes.
/// Removes any older sidecar first, so a failed or superseded send never leaves a stale entry
/// marked valid; when the destination changed underneath us, no sidecar is written and the
/// next `get` hashes the actual contents.
async fn publish_if_identity(path: &Path, stamp: &FileStamp, hash: &str) {
    remove_sidecar(path).await;
    if let Ok(meta) = fs::metadata(path).await
        && meta.is_file()
        && stamp.matches(&meta)
    {
        let _ = write_sidecar(path, &meta, hash).await;
    }
}

/// Records `hash` for the file at `path` after a `send`, but only if the destination still
/// refers to the post-rename file identified by `stamp` (see [`publish_if_identity`]). `None`
/// means the post-rename check could not trust the destination, so only stale cache is removed.
pub(super) async fn record_hash(path: &Path, stamp: Option<FileStamp>, hash: &str) {
    match stamp {
        Some(stamp) => publish_if_identity(path, &stamp, hash).await,
        None => remove_sidecar(path).await,
    }
}

/// Returns the cached hash of `from` before a rename, together with the source's identity
/// stamp, if its sidecar still matches `from`'s current metadata.
pub(super) async fn cached_hash_before_rename(
    from: &Path,
    meta: &std::fs::Metadata,
) -> Option<(FileStamp, String)> {
    cached_hash(from, meta)
        .await
        .map(|hash| (stamp_of(meta), hash))
}

/// Moves a file's hash across `fs::rename(from, to)`: the source sidecar's valid hash is
/// re-keyed to `to`'s new stat only if `to` is still the same file identity, and stale
/// sidecars on either side are removed.
pub(super) async fn finish_rename(from: &Path, to: &Path, cached: Option<(FileStamp, String)>) {
    remove_sidecar(from).await;
    if let Some((stamp, hash)) = cached {
        publish_if_identity(to, &stamp, &hash).await;
    } else {
        remove_sidecar(to).await;
    }
}
