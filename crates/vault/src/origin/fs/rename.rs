//! Platform moves that refuse to overwrite an existing destination in the same syscall.

use std::{
    io,
    path::{Path, PathBuf},
};

pub(super) async fn no_replace(from: PathBuf, to: PathBuf) -> io::Result<()> {
    tokio::task::spawn_blocking(move || rename(&from, &to))
        .await
        .map_err(io::Error::other)?
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn rename(from: &Path, to: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};

    renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE)?;
    Ok(())
}

#[cfg(windows)]
fn rename(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

    // Canonicalize the parents for verbatim paths (including long paths), but keep the
    // requested basename and don't follow a symlink that is itself being renamed.
    fn wide(path: &Path) -> io::Result<Vec<u16>> {
        let (parent, name) = path
            .parent()
            .zip(path.file_name())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing filename"))?;
        Ok(std::fs::canonicalize(parent)?
            .join(name)
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect())
    }

    let from = wide(from)?;
    let to = wide(to)?;
    // Both pointers refer to live, NUL-terminated buffers. No flags means no replace or copy.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn rename(_from: &Path, _to: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "this platform does not support atomic rename without replacement",
    ))
}
