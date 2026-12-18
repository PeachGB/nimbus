//! Starting gpui on Linux without panicking when no desktop can be reached.
//!
//! `gpui_platform_linux` connects to the display server before the app finishes launching, in
//! `LinuxPlatform::connect_initially`. If `WAYLAND_DISPLAY` names a missing socket or `DISPLAY`
//! points at an unreachable X server, that connection fails and upstream panics during startup.
//! If neither variable is set, upstream starts headless without panicking, so the app keeps
//! running with an invisible window. Starting the app explicitly headless skips that first
//! connection, and asking the running app to switch to windowed mode makes the same attempt
//! and returns the failure as an error task instead (or names no display server when neither
//! variable is set). On Linux this module uses that order so startup failures become a plain
//! message and exit status 1; every other platform keeps gpui's normal startup path.

use std::process::ExitCode;

use gpui::App;

#[cfg(target_os = "linux")]
use std::{cell::Cell, ffi::OsString, rc::Rc};

#[cfg(target_os = "linux")]
use gpui::{GraphicalEnvironment, WindowingRequest};

/// Starts the app and returns the process exit code.
///
/// On platforms other than Linux this runs gpui's normal windowed startup and returns
/// [`ExitCode::SUCCESS`]. On Linux, `on_connected` runs only after the display server
/// connection succeeds; if the connection fails, the reason is reported on stderr and this
/// returns [`ExitCode::FAILURE`].
pub fn run(on_connected: impl FnOnce(&mut App) + 'static) -> ExitCode {
    #[cfg(not(target_os = "linux"))]
    {
        gpui_platform::application()
            .with_assets(crate::assets::Assets)
            .run(on_connected);
        ExitCode::SUCCESS
    }

    #[cfg(target_os = "linux")]
    {
        if connect_and_run(on_connected) {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        }
    }
}

/// Connects on Linux and returns whether the display connection succeeded.
///
/// `run` turns this bool into an [`ExitCode`], and the process tests use it to exit with a
/// distinguishable status because `ExitCode` can't be compared in-process.
#[cfg(target_os = "linux")]
pub(crate) fn connect_and_run(on_connected: impl FnOnce(&mut App) + 'static) -> bool {
    let mut environment = GraphicalEnvironment::detect();
    // Creating the Linux platform removes XDG_ACTIVATION_TOKEN from the process environment and
    // only its startup connection reads it. The startup connection below is headless, so take
    // the token first and put it on the environment where we request windowed mode. Without
    // this the first window loses focus on Wayland.
    environment.activation_token = std::env::var("XDG_ACTIVATION_TOKEN")
        .ok()
        .filter(|token| !token.is_empty());

    let failed = Rc::new(Cell::new(false));
    let failed_in_callback = failed.clone();
    gpui_platform::application()
        .with_assets(crate::assets::Assets)
        // Upstream's initial windowed connection panics when it can't reach the display server.
        // Starting headless skips that connection; requesting windowed mode from the running
        // app makes the same connection and reports failure through the returned task.
        .with_windowing(WindowingRequest::Headless)
        .run(move |cx| {
            // Upstream drops an inherited WAYLAND_SOCKET when starting headless, and a request
            // can't carry one, so this connection always goes through WAYLAND_DISPLAY. Upstream
            // needs that variable set to choose Wayland anyway, but a launcher that passes a
            // socket must now also name a display that can be reached.
            let request = cx.request_windowing(WindowingRequest::Windowed(environment.clone()));
            cx.spawn(async move |cx| match request.await {
                Ok(()) => cx.update(on_connected),
                Err(error) => {
                    let message = startup_failure_message(&environment, &error);
                    crate::diagnostic::report_startup_failure(&message);
                    failed_in_callback.set(true);
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
        });
    !failed.get()
}

/// Builds the plain-language message for a failed Linux display connection.
///
/// Empty variables count as unset, the same way upstream's backend selection treats them.
#[cfg(target_os = "linux")]
fn startup_failure_message(environment: &GraphicalEnvironment, error: &anyhow::Error) -> String {
    fn is_set(value: &Option<OsString>) -> bool {
        value.as_ref().is_some_and(|value| !value.is_empty())
    }

    if is_set(&environment.wayland_display) || is_set(&environment.x11_display) {
        format!(
            "Nimbus couldn't connect to your desktop, so it can't open a window. Check that \
             you're running it inside a graphical session. Details: {error:#}"
        )
    } else {
        "Nimbus couldn't find a desktop to open its window on: neither WAYLAND_DISPLAY \
         nor DISPLAY is set. Start it from inside a graphical session."
            .to_string()
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "tests/windowing.rs"]
mod tests;
