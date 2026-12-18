//! Core session/vault-management logic shared by nimbus's frontends (`nimbus-cli`,
//! `nimbus-tui` and `nimbus-gui`). Owns the `App` (registered vaults, current vault/cwd, the
//! local staging vault) and the on-disk app config it's built from; frontends drive it through
//! `App`'s methods and are responsible for their own input/output loop.
//!
//! `App` exposes two overlapping surfaces: the command methods (`cd`, `cp`, `delete`, ...),
//! which mirror what a user types, and data-returning ones (`vault_names`, `list_cwd`,
//! `fetch_object_bytes`, `write_object_bytes`, `upload`, `download`) for a frontend that
//! renders rather than prints, with [`progress`] for reporting how far a transfer has got.
//! [`queue`] layers a bounded background job queue over the same resolved operations for a
//! frontend that wants to keep its event loop responsive while a transfer runs.
//!
//! [`opener`] hands a fetched copy of an object to something outside nimbus: the OS's
//! file-association handler, a text editor, or the file itself as a program. Every frontend
//! that opens files needs the same sniffing and the same private scratch directory, so they
//! live here; launching a process isn't terminal code, and taking the terminal back from one
//! stays the frontend's job. There is no terminal or UI code here.

pub mod app;
pub mod config;
pub mod opener;
pub mod progress;
pub mod queue;
pub mod session_manager;
pub mod vault_creation;

/// What a push/pull did, as returned by [`app::App::push`] / [`app::App::pull`].
pub use nimbus_vault::vault::{SyncConflict, SyncReport};

/// How far a transfer has got, as reported to [`app::App::upload`] / [`app::App::download`].
pub use progress::{CancelToken, Cancelled, Progress, TransferEvent};

/// Vault registration bindings shared by planned jobs and every frontend.
pub use app::{
    AppHandle, RegistrationId, VaultRef, VaultRegistration, WriteGate, is_stale_registration,
    stale_registration_name,
};
