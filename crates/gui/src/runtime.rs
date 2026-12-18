//! The bridge between gpui and tokio: the one place the two executors meet.
//!
//! gpui runs its own executor on the UI thread, while nimbus-core (and everything under it: the
//! vault origins, reqwest, the daemon client) needs tokio. So the app owns one multi-thread
//! tokio runtime, kept as a gpui global. A session call is spawned onto it with [`spawn`], and
//! the returned `JoinHandle` (a plain future) is awaited from a gpui task, which then updates
//! the entities with the answer. The UI thread never blocks on a vault.

use std::future::Future;

use gpui::{App, Global};

/// The app's tokio runtime.
pub struct Runtime(tokio::runtime::Runtime);

impl Global for Runtime {}

impl Runtime {
    /// Starts the runtime and makes it available to [`spawn`]. Two workers are plenty: vault
    /// calls mostly wait on I/O, and the session lock plus the per-user write gate serialise
    /// the mutating calls.
    pub fn init(cx: &mut App) -> std::io::Result<()> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(2)
            .thread_name("nimbus-gui-tokio")
            .build()?;
        cx.set_global(Runtime(runtime));
        Ok(())
    }
}

/// Runs `future` on the tokio runtime. Await the handle from a gpui task (`cx.spawn`); it
/// resolves to `Err` only if the future panicked.
///
/// # Panics
///
/// If [`Runtime::init`] wasn't called: a programming error, caught by every test that opens a
/// window.
pub fn spawn<F>(cx: &App, future: F) -> tokio::task::JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    cx.global::<Runtime>().0.spawn(future)
}
