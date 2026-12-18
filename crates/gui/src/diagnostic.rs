//! Reporting a failure that happens before the window exists, when the in-app Transfers &
//! activity list cannot show it.
//!
//! On Windows the release binary is a GUI-subsystem executable with no console, so `eprintln!`
//! would be invisible when launched from the Start Menu or Explorer. Show a native error dialog
//! there instead; everywhere else keep the message on stderr.

/// Shows `message` to the user when the window cannot show it: a native Windows error dialog on
/// Windows, stderr elsewhere. Plain language, same wording as the app would use in its activity
/// list.
pub fn report_startup_failure(message: &str) {
    #[cfg(target_os = "windows")]
    {
        show_error_dialog("Nimbus", message);
    }
    #[cfg(not(target_os = "windows"))]
    {
        eprintln!("{message}");
    }
}

#[cfg(target_os = "windows")]
fn show_error_dialog(caption: &str, message: &str) {
    use std::ptr;
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};

    let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain([0]).collect() };
    let caption = wide(caption);
    let message = wide(message);
    // SAFETY: both buffers are NUL-terminated UTF-16 and live for the whole call; there is no
    // owner window because the failure happened before one could open.
    unsafe {
        MessageBoxW(
            ptr::null_mut(),
            message.as_ptr(),
            caption.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}
