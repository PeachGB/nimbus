//! Progress reporting and cooperative cancellation for transfers
//! ([`crate::app::App::upload`], [`crate::app::App::download`] and the operations a background
//! [`crate::queue::JobQueue`] runs).
//!
//! The copy itself doesn't know how a frontend draws progress, or on which thread, so it only
//! calls a [`Progress`] with each [`TransferEvent`] as it happens. The bytes are counted as they
//! stream past rather than after the fact: buffering a file to measure it would hold all of it in
//! memory, and the count would arrive only once the file was already done.
//!
//! A [`Progress`] can also carry a [`CancelToken`]. The transfer loops check it between files
//! and for every stream chunk, returning [`Cancelled`] through the ordinary error path so a
//! partial copy is cleaned up and a move's source is left intact.

use std::{fmt, path::PathBuf, sync::Arc};

use anyhow::Result;
use futures::StreamExt;
use nimbus_vault::origin::ByteStream;

/// One step of a transfer, as reported to a [`Progress`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferEvent {
    /// Reported once, before the first `File`: how many files the transfer will copy and their
    /// combined size, or `None` for the size when the source doesn't know every file's.
    Total { files: u64, bytes: Option<u64> },
    /// A file started: its path relative to the parent of the transfer's top object (so the top
    /// object's own name comes first, e.g. `photos/2024/a.jpg`), and its size if the source knows
    /// it.
    File { path: PathBuf, size: Option<u64> },
    /// `n` more bytes of the current file were passed on to the destination.
    Bytes(u64),
}

/// A cooperative cancellation flag shared by a running operation and whoever wants to stop it.
///
/// Cheap to clone and safe to share across threads. Setting it doesn't interrupt a call that is
/// already inside an origin, but the transfer loops notice it before the next file and before
/// each stream chunk is passed on.
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<std::sync::atomic::AtomicBool>);

impl CancelToken {
    /// A fresh, not-yet-cancelled token.
    pub fn new() -> Self {
        Self::default()
    }

    /// Asks the operation to stop at its next check.
    pub fn cancel(&self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether cancellation has been requested.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The ordinary error a cancelled transfer returns: [`Cancelled`] when the token has been
    /// set, otherwise `Ok(())`.
    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            Err(Cancelled.into())
        } else {
            Ok(())
        }
    }
}

/// A transfer stopped because its [`CancelToken`] was set. It travels through the same `Result`
/// path as any other failure so cleanup code runs; callers and the job queue recognise it as a
/// cancellation rather than reporting it as an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cancelled;

impl fmt::Display for Cancelled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("transfer cancelled")
    }
}

impl std::error::Error for Cancelled {}

/// A callback for transfer progress: cheap to clone, callable from any thread.
///
/// `Send + Sync` because a frontend typically runs the transfer on an async task and updates its
/// UI from another thread; the callback is where it hands each event across. A progress value can
/// also carry a [`CancelToken`] (see [`Progress::with_cancel`]) that the transfer checks between
/// files and stream chunks.
#[derive(Clone)]
pub struct Progress {
    report: Arc<dyn Fn(TransferEvent) + Send + Sync>,
    cancel: Option<CancelToken>,
}

impl Progress {
    /// Wraps `f`, which is called once per [`TransferEvent`].
    pub fn new(f: impl Fn(TransferEvent) + Send + Sync + 'static) -> Self {
        Progress {
            report: Arc::new(f),
            cancel: None,
        }
    }

    /// Attaches `cancel`, so this progress value also stops the transfer cooperatively at its
    /// next file or stream-chunk check (returning [`Cancelled`] through the error path).
    pub fn with_cancel(mut self, cancel: CancelToken) -> Self {
        self.cancel = Some(cancel);
        self
    }

    /// Whether cancellation has been requested for this transfer.
    pub fn is_cancelled(&self) -> bool {
        self.cancel.as_ref().is_some_and(CancelToken::is_cancelled)
    }

    /// Fails with [`Cancelled`] when cancellation has been requested.
    pub(crate) fn check_cancelled(&self) -> Result<()> {
        match &self.cancel {
            Some(token) => token.check(),
            None => Ok(()),
        }
    }

    /// Passes `event` on to the callback.
    pub fn report(&self, event: TransferEvent) {
        (self.report)(event)
    }

    /// `stream`, reporting [`TransferEvent::Bytes`] for each chunk as it passes through. The
    /// chunks themselves are passed on untouched, one at a time, so nothing is buffered.
    ///
    /// A cancellation requested before a chunk is passed on ends the stream with an error, which
    /// the transfer propagates through its ordinary cleanup path.
    pub(crate) fn count(&self, stream: ByteStream) -> ByteStream {
        let progress = self.clone();
        Box::pin(stream.map(move |chunk| {
            if progress.is_cancelled() {
                return Err(nimbus_vault::error::VaultError::Generic(
                    Cancelled.to_string(),
                ));
            }
            match chunk {
                Ok(chunk) => {
                    progress.report(TransferEvent::Bytes(chunk.len() as u64));
                    Ok(chunk)
                }
                Err(error) => Err(error),
            }
        }))
    }
}

impl fmt::Debug for Progress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Progress(..)")
    }
}

/// Maps a failed transfer step to [`Cancelled`] when `progress` carries a token that has been
/// set, so cleanup errors never surface as a scary generic failure after a cancel request.
pub(crate) fn cancelled_or(
    progress: Option<&Progress>,
    error: impl Into<anyhow::Error>,
) -> anyhow::Error {
    if progress.is_some_and(Progress::is_cancelled) {
        Cancelled.into()
    } else {
        error.into()
    }
}
