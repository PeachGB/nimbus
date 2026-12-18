//! Handing a fetched copy of an object to something outside nimbus: the OS's file-association
//! handler, a text editor, or the file itself as a program.
//!
//! None of this touches a terminal, but a frontend that runs in one must release it (raw mode,
//! alt screen, its own input-reading thread) before calling [`run_executable`],
//! [`try_os_open`] or [`editor_command`]: what they launch may take over the tty until it exits.

use std::{
    path::Path,
    process::{Command, ExitStatus},
};

/// Whether the fetched bytes look like a program to run rather than a document to open.
///
/// Sniffs the content, because a vault stores bytes and names — not permission bits — so the temp
/// copy never arrives with an executable mode to test, and plenty of executables have no
/// extension at all. Only formats this platform can actually execute count: a PE on Linux or an
/// ELF on Windows is just a file you happen to be holding, and the OS opener is a better answer
/// for it than a guaranteed `Exec format error`. (Gating Mach-O on macOS also sidesteps the Java
/// class file, which shares the fat-binary `CAFEBABE` magic.)
pub fn is_executable(bytes: &[u8], path: &Path) -> bool {
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);

    // A shebang line is the one marker that means "run me" regardless of what follows it.
    if bytes.starts_with(b"#!") {
        return true;
    }
    if cfg!(target_os = "windows") {
        // On Windows it's the extension that decides, not the content: `.bat`/`.cmd` are plain
        // text, and `MZ` alone also covers DLLs and other things that aren't entry points.
        return match extension.as_deref() {
            Some("bat" | "cmd") => true,
            Some("exe" | "com") => bytes.starts_with(b"MZ"),
            _ => false,
        };
    }
    if cfg!(target_os = "macos") {
        const MACH_O: [&[u8; 4]; 6] = [
            b"\xFE\xED\xFA\xCE", // 32-bit, big-endian
            b"\xCE\xFA\xED\xFE", // 32-bit, little-endian
            b"\xFE\xED\xFA\xCF", // 64-bit, big-endian
            b"\xCF\xFA\xED\xFE", // 64-bit, little-endian
            b"\xCA\xFE\xBA\xBE", // universal ("fat") binary
            b"\xBE\xBA\xFE\xCA",
        ];
        return MACH_O.iter().any(|magic| bytes.starts_with(*magic));
    }
    bytes.starts_with(b"\x7FELF")
}

/// Creates the directory that temp copies of opened objects are written to: unique, under the
/// system temp directory, and **0700** on Unix, so other users can't read the copies or plant a
/// symlink for a write to follow. `tempfile` makes its temp *files* private by default but not
/// its directories (those get the umask's usual 0755), hence the explicit mode. Deleted when the
/// returned `TempDir` is dropped. `prefix` starts its name (`nimbus-tui-`, say), so a leftover
/// copy can be traced back to the frontend that made it.
pub fn private_scratch_dir(prefix: &str) -> std::io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(prefix);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    builder.tempdir()
}

/// Runs the temp copy at `path` as a program, attached to our stdio, and waits for it to exit.
///
/// The caller is expected to have released the terminal first (raw mode, alt screen, its own
/// input-reading thread), same as for [`try_os_open`] and [`editor_command`] — a program run this
/// way owns the tty until it's done. The child inherits our working directory, so whatever it
/// writes relative to the cwd lands where the user started the TUI rather than buried next to the
/// temp copy. An `Err` means it couldn't be started at all, which is the caller's cue to fall
/// back to opening the file instead.
///
/// On Windows, `CreateProcess` can't run a batch file directly, so a `.bat`/`.cmd` goes through
/// `cmd.exe`; its path is quoted and escaped (see `batch_c_argument`) so characters such as
/// `&`, `|` and `%` in a vault object's name are never treated as shell syntax.
pub fn run_executable(path: &Path) -> std::io::Result<ExitStatus> {
    #[cfg(unix)]
    {
        // The bytes came from a vault, which doesn't carry a mode, so the temp copy is written
        // 0o644 and would fail with EACCES however valid its contents are.
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(path)?.permissions();
        permissions.set_mode(permissions.mode() | 0o700);
        std::fs::set_permissions(path, permissions)?;
    }

    #[cfg(target_os = "windows")]
    if is_batch_script(path) {
        return run_batch_script(path);
    }

    Command::new(path).status()
}

/// Whether `path` names a Windows batch script, which can only be run through `cmd.exe`.
#[cfg(any(target_os = "windows", test))]
fn is_batch_script(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("bat" | "cmd")
    )
}

/// Runs the batch script at `path` through `cmd.exe`, with its path quoted and `%` escaped so no
/// character in a vault object's name is read as an operator or a variable reference.
#[cfg(target_os = "windows")]
fn run_batch_script(path: &Path) -> std::io::Result<ExitStatus> {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
    use std::os::windows::process::CommandExt as _;

    let script: Vec<u16> = path.as_os_str().encode_wide().collect();
    let argument = OsString::from_wide(&batch_c_argument(&script));
    // `/D` skips AutoRun commands, `/V:OFF` keeps `!` in the name literal, and `/E:ON` enables
    // the substring expansion that `batch_c_argument` uses to neutralise `%`.
    Command::new("cmd.exe")
        .arg("/D")
        .arg("/E:ON")
        .arg("/V:OFF")
        .arg("/C")
        .raw_arg(argument)
        .status()
}

/// The raw `/C` argument that runs the batch file whose UTF-16 path is `script`.
///
/// `cmd /C` strips the first and last quote of its argument when special characters such as
/// `&` or `|` sit between them, so the path is wrapped in a second pair of quotes: the argument
/// is `""<path>""`, and after the outer pair is stripped cmd executes the quoted path. `%` is
/// expanded even inside quotes, so each `%` is preceded by `%%cd:~,`, the no-op substring
/// expansion Rust's standard library uses for batch arguments; cmd then leaves the name's `%`
/// literal instead of treating the text between two of them as a variable. With `/E:ON` and
/// `/V:OFF` (see `run_batch_script`), `&`, `|`, `^`, spaces and Unicode are ordinary filename
/// text.
#[cfg(any(target_os = "windows", test))]
fn batch_c_argument(script: &[u16]) -> Vec<u16> {
    let mut argument: Vec<u16> = "\"\"".encode_utf16().collect();
    for &unit in script {
        if unit == u16::from(b'%') {
            // The prefix precedes this `%`, so the pair reads `%%cd:~,%`.
            argument.extend("%%cd:~,".encode_utf16());
        }
        argument.push(unit);
    }
    argument.extend("\"\"".encode_utf16());
    argument
}

/// Tries the OS's default file-association opener for `path`: `open` on macOS, `xdg-open`
/// elsewhere, and `ShellExecuteW` with the `open` verb on Windows.
///
/// On Unix it inherits our real stdio rather than redirecting it — the resolved association
/// isn't necessarily a detached GUI app (a desktop entry can be `Terminal=true`, as most CLI
/// tools' are, in which case the opener execs it attached straight to our controlling terminal);
/// the caller is expected to have already released the terminal (raw mode, alt screen, its own
/// input-reading thread) before calling this, same as it does for the `editor_command` fallback.
/// On Windows the wide-string API is called directly rather than through `cmd /C start`, so
/// characters such as `&`, `|` and `%` in a file name are never parsed by a shell. Returns
/// whether it reported success — `xdg-open` in particular exits non-zero when no application is
/// associated with the file type, which is the caller's cue to fall back to a text editor.
pub fn try_os_open(path: &Path) -> bool {
    #[cfg(target_os = "windows")]
    {
        windows_shell_open(path)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let mut cmd = if cfg!(target_os = "macos") {
            let mut c = Command::new("open");
            c.arg(path);
            c
        } else {
            let mut c = Command::new("xdg-open");
            c.arg(path);
            c
        };
        matches!(cmd.status(), Ok(status) if status.success())
    }
}

/// Hands `path` to the Windows shell's default handler for the `open` verb. `ShellExecuteW`
/// returns a value greater than 32 on success, and the path is passed as UTF-16 rather than
/// through a command line, so no shell metacharacter in a file name can be interpreted.
/// COM is initialized as apartment-threaded on this calling thread for the shell call and
/// uninitialized on the same thread when it succeeded; if initialization fails, returns false
/// so the caller can fall back to the text editor.
#[cfg(target_os = "windows")]
fn windows_shell_open(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::{
        System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
        UI::Shell::ShellExecuteW,
        UI::WindowsAndMessaging::SW_SHOWNORMAL,
    };

    let path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let verb: Vec<u16> = "open".encode_utf16().chain(Some(0)).collect();
    // Safety: COM is initialized and uninitialized on this same thread, and both NUL-terminated
    // UTF-16 strings live on the stack for the whole call. S_OK and S_FALSE are both >= 0 and
    // both require CoUninitialize; a failed HRESULT is negative.
    let result = unsafe {
        let initialized = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        if initialized < 0 {
            return false;
        }
        let result = ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            path.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        );
        CoUninitialize();
        result
    };
    result as isize > 32
}

/// Builds the fallback text editor command for files with no (or no working) OS association:
/// `$EDITOR`/`$VISUAL` if set, else a platform-sensible default.
pub fn editor_command() -> Command {
    let editor = std::env::var("EDITOR")
        .or_else(|_| std::env::var("VISUAL"))
        .unwrap_or_else(|_| {
            if cfg!(target_os = "windows") {
                "notepad".to_string()
            } else {
                "vi".to_string()
            }
        });
    Command::new(editor)
}

#[cfg(test)]
#[path = "tests/opener.rs"]
mod tests;
