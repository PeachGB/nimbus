//! Small filesystem helpers shared by [`crate::origin::fs::OriginFileSystem`] and by the crates
//! that persist their own files (session state, vault and daemon configs).

use std::{
    io::Write,
    path::{Path, PathBuf},
};
use zeroize::{Zeroize, Zeroizing};

/// Prefix of the in-flight temp files written next to a destination before they are renamed
/// over it. [`OriginFileSystem`](crate::origin::fs::OriginFileSystem)'s
/// [`Origin::list`](crate::origin::Origin::list) hides entries with this prefix.
pub const TEMP_PREFIX: &str = ".nimbus-tmp.";

/// A unique, hidden path next to `path` — same directory, so a later `rename` onto `path` stays
/// on one filesystem and is atomic.
pub fn temp_sibling(path: &Path) -> std::io::Result<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let invalid = |what: &str| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} has no {what}", path.display()),
        )
    };
    let parent = path.parent().ok_or_else(|| invalid("parent directory"))?;
    let name = path
        .file_name()
        .ok_or_else(|| invalid("file name"))?
        .to_string_lossy();
    Ok(parent.join(format!(
        "{TEMP_PREFIX}{name}.{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )))
}

/// Whether `a` and `b` name the same filesystem entry, comparing the entries themselves
/// (not what a final symlink points at). On Unix this is device + inode; on Windows it opens
/// each with `FILE_FLAG_OPEN_REPARSE_POINT` and compares volume serial + file index. Used by
/// alias checks for local vault configurations and by symlink-safe directory handling.
pub fn same_entry_no_follow(a: &Path, b: &Path) -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let a = std::fs::symlink_metadata(a)?;
        let b = std::fs::symlink_metadata(b)?;
        Ok(a.dev() == b.dev() && a.ino() == b.ino())
    }
    #[cfg(windows)]
    {
        fn identity(path: &Path) -> std::io::Result<(u32, u64)> {
            use std::os::windows::fs::OpenOptionsExt as _;
            use std::os::windows::io::AsRawHandle as _;
            use windows_sys::Win32::Storage::FileSystem::{
                BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS,
                FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, GetFileInformationByHandle,
            };

            let file = std::fs::OpenOptions::new()
                .access_mode(FILE_READ_ATTRIBUTES)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(path)?;
            let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: `file` is a live handle and `info` is a valid writable buffer.
            let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle().cast(), &mut info) };
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok((
                info.dwVolumeSerialNumber,
                ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64,
            ))
        }
        Ok(identity(a)? == identity(b)?)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let a = std::fs::canonicalize(a)?;
        let b = std::fs::canonicalize(b)?;
        Ok(a == b)
    }
}

/// Opens directory `path` itself without following a final symlink, for owner-only directory
/// hardening. On Linux and macOS this uses `rustix`'s per-architecture open flags (so it is
/// correct on aarch64, arm and powerpc too, not just x86_64). On other Unix targets it falls
/// back to checking the entry with `symlink_metadata` before opening, which narrows but cannot
/// close the check/open race; supported desktop targets are Linux, macOS and Windows.
#[cfg(unix)]
pub fn open_directory_nofollow(path: &Path) -> std::io::Result<std::fs::File> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::fs::{Mode, OFlags};
        let fd = rustix::fs::open(
            path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW,
            Mode::empty(),
        )
        .map_err(std::io::Error::from)?;
        Ok(std::fs::File::from(fd))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let meta = std::fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("{} is not a directory", path.display()),
            ));
        }
        std::fs::File::open(path)
    }
}

/// Replaces `path` with `bytes` atomically: a reader (or a crash) sees either the old file or
/// the complete new one, never a truncated mix. Writes a sibling temp file, fsyncs it, renames
/// it over `path`, then fsyncs the directory so the rename itself survives a crash.
///
/// `mode` (Unix only) sets the new file's permissions — e.g. `Some(0o600)` for anything holding
/// a secret. It is applied before the data is written, so the file is never briefly readable
/// with looser permissions. With `None`, an existing file keeps its permissions and a new one
/// gets the process default. Missing parent directories are created.
///
/// # Examples
///
/// ```
/// let dir = tempfile::tempdir()?;
/// let path = dir.path().join("state.toml");
/// nimbus_vault::fsutil::atomic_write(&path, b"cwd = \"/\"\n", Some(0o600))?;
/// assert_eq!(std::fs::read(&path)?, b"cwd = \"/\"\n");
/// # Ok::<(), std::io::Error>(())
/// ```
pub fn atomic_write(path: &Path, bytes: &[u8], mode: Option<u32>) -> std::io::Result<()> {
    atomic_place(path, bytes, mode, |tmp| std::fs::rename(tmp, path))
}

/// Publishes a new file with the same completeness and permissions as [`atomic_write`].
/// Linking the finished temp file refuses to replace an existing destination.
pub fn atomic_create(path: &Path, bytes: &[u8], mode: Option<u32>) -> std::io::Result<()> {
    atomic_place(path, bytes, mode, |tmp| {
        std::fs::hard_link(tmp, path)?;
        let _ = std::fs::remove_file(tmp);
        Ok(())
    })
}

fn atomic_place(
    path: &Path,
    bytes: &[u8],
    mode: Option<u32>,
    place: impl FnOnce(&Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = temp_sibling(path)?;

    let result = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        if let Some(mode) = mode {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(mode);
        }
        let mut file = options.open(&tmp)?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // `mode` above is still filtered by the umask; set it exactly. Without an explicit
            // mode, carry over the permissions of the file being replaced.
            let permissions = match mode {
                Some(mode) => Some(std::fs::Permissions::from_mode(mode)),
                None => std::fs::metadata(path).ok().map(|m| m.permissions()),
            };
            if let Some(permissions) = permissions {
                file.set_permissions(permissions)?;
            }
        }
        #[cfg(not(unix))]
        let _ = mode;

        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        place(&tmp)
    })();

    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    sync_parent_dir(path);
    Ok(())
}

/// Best-effort fsync of `path`'s parent directory, which is what makes a completed `rename`
/// durable. Not every platform allows opening a directory, hence no error.
pub fn sync_parent_dir(path: &Path) {
    #[cfg(unix)]
    if let Some(parent) = path.parent()
        && let Ok(dir) = std::fs::File::open(if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        })
    {
        let _ = dir.sync_all();
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// The directory a config file's relative paths resolve against: the parent of `config_path`
/// made absolute against the cwd ([`std::path::absolute`], so no symlink resolution and the
/// file needn't exist). Being absolute is what makes the result independent of a later cwd.
///
/// # Examples
///
/// ```
/// use std::path::Path;
/// use nimbus_vault::fsutil::config_dir;
///
/// let dir = tempfile::tempdir()?;
/// let parent = dir.path().join("nimbus");
/// assert_eq!(config_dir(&parent.join("vault.toml"))?, parent);
/// assert_eq!(config_dir(Path::new("vault.toml"))?, std::env::current_dir()?);
/// # Ok::<(), std::io::Error>(())
/// ```
pub fn config_dir(config_path: &Path) -> std::io::Result<PathBuf> {
    let absolute = std::path::absolute(config_path)?;
    Ok(absolute.parent().map(Path::to_path_buf).unwrap_or(absolute))
}

/// `path` if it is absolute, else `dir.join(path)`. No normalization, no filesystem access.
///
/// # Examples
///
/// ```
/// use std::path::{Path, PathBuf};
/// use nimbus_vault::fsutil::resolve_against;
///
/// let dir = Path::new("/etc/nimbus");
/// assert_eq!(resolve_against(dir, "data".into()), PathBuf::from("/etc/nimbus/data"));
/// assert_eq!(resolve_against(dir, "/srv/data".into()), PathBuf::from("/srv/data"));
/// ```
pub fn resolve_against(dir: &Path, path: PathBuf) -> PathBuf {
    match path.is_absolute() {
        true => path,
        false => dir.join(path),
    }
}

/// Reads a secret kept alone in a file, such as a bearer token. The contents are used
/// verbatim, except that trailing `\r` and `\n` are dropped: an editor or `echo` adds a newline
/// that isn't part of the secret. Leading and inner whitespace stay. `path` is used as given,
/// with no `~` expansion. A file that is empty after trimming is an `InvalidData` error, so an
/// empty file can't quietly mean "no secret". So is a file that isn't UTF-8.
///
/// # Examples
///
/// ```
/// let dir = tempfile::tempdir()?;
/// let path = dir.path().join("token");
/// std::fs::write(&path, "s3cr3t\n")?;
/// assert_eq!(nimbus_vault::fsutil::read_secret(&path)?, "s3cr3t");
/// # Ok::<(), std::io::Error>(())
/// ```
pub fn read_secret(path: &Path) -> std::io::Result<String> {
    read_secret_zeroizing(path).map(|secret| secret.as_str().to_owned())
}

/// [`read_secret`], with the secret kept in a buffer that is wiped when dropped. The file is
/// read into that buffer, trimmed in place and turned into the string without a copy, so no
/// unwiped copy of the text is left in freed memory (beyond what the OS keeps). For key
/// material.
pub fn read_secret_zeroizing(path: &Path) -> std::io::Result<Zeroizing<String>> {
    decode_secret(Zeroizing::new(std::fs::read(path)?))
}

/// Reads a bearer token, refusing group or other permissions on Unix. Check the open
/// file so the permissions apply to the same file whose contents are read.
pub fn read_token_file(path: &Path) -> std::io::Result<Zeroizing<String>> {
    use std::io::Read as _;

    let mut file = std::fs::File::open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        if file.metadata()?.permissions().mode() & 0o077 != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "the token file must be private (for example, chmod 600)",
            ));
        }
    }
    let mut bytes = Zeroizing::new(Vec::new());
    file.read_to_end(&mut bytes)?;
    decode_secret(bytes)
}

fn decode_secret(mut bytes: Zeroizing<Vec<u8>>) -> std::io::Result<Zeroizing<String>> {
    let len = bytes
        .iter()
        .rposition(|&b| b != b'\r' && b != b'\n')
        .map_or(0, |last| last + 1);
    bytes.truncate(len);
    if bytes.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "the file is empty",
        ));
    }
    match String::from_utf8(std::mem::take(&mut *bytes)) {
        Ok(text) => Ok(Zeroizing::new(text)),
        Err(error) => {
            error.into_bytes().zeroize();
            Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "the file isn't UTF-8 text",
            ))
        }
    }
}

#[cfg(test)]
#[path = "tests/fsutil.rs"]
mod tests;
