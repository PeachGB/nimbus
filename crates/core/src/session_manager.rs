//! Server-side sessions: one single-user [`App`] per authenticated identity.
//!
//! [`App`] is deliberately single-user: it holds one vault registry, one current vault and
//! folder, one local vault root, and one session file. That fits a terminal, where one person
//! owns the process, but a server that serves many people from one process must not let them
//! share a cwd or overwrite each other's session. [`SessionManager`] maps an authenticated
//! identity to its own [`UserSession`] — its own [`App`], its own `state_path`
//! (`<users-root>/<identity>/session.toml`), and its own `LOCAL` vault rooted at
//! `<users-root>/<identity>/local`, never the server process's `$HOME`. The per-identity
//! directories are created owner-only on Unix (`0700`).
//!
//! Each session sits behind its own asynchronous lock, so two identities never block each
//! other. A frontend can also clone [`UserSession::handle`] ([`AppHandle`]) to read and list
//! vaults without taking that lock, which is what keeps browsing responsive while a transfer
//! runs for the same user.
//!
//! # Identity names
//!
//! An identity becomes one directory name, so [`validate_identity`] allows only a conservative
//! ASCII subset: it must start with an ASCII letter or digit, contain only ASCII letters,
//! digits, `-`, `_` and `.`, not end with `.`, be 1–64 bytes long, and not be a Windows reserved
//! device name. Path separators, `..`, NUL, and non-ASCII bytes are rejected rather than
//! silently encoded, so an access-config typo fails at startup instead of creating an
//! unexpected path. [`SessionManager::session`] validates again before joining.
//!
//! Identity names are compared case-sensitively, but names that differ only in ASCII case are
//! refused as colliding duplicates wherever identities are registered: here, against both open
//! sessions and existing entries under the users root; in the daemon's `[auth]` users and
//! `[access]` keys; and in known-identity matching (`[access]` keys must match the configured
//! spelling exactly). On a case-insensitive filesystem (Windows, default macOS) `Alice` and
//! `alice` would otherwise join to the same directory, sharing one session file and private
//! `LOCAL` vault. Rejecting the collision on every platform means a config that works on Linux
//! does not fail or share state after being copied to Windows or macOS. The same spelling
//! still returns the same session. The special `anonymous` and `bearer` identities keep their
//! exact spelling, so existing configs keep working.
//!
//! # Vault access
//!
//! A session is opened with the vault config paths it may see. Only those vaults (plus its
//! private `LOCAL` vault) are opened into its [`App`]; the session never reads the process's
//! `CliConfig` or a shared registry. The grants passed on the first call for an identity are
//! fixed for that session; later calls for the same identity return the same [`UserSession`].
//! To change what an identity may see, create a new [`SessionManager`] (or restart the server).
//! A daemon that serves `Vault`s directly rather than through `App` enforces access in its own
//! request layer against the same rule: list only granted vaults and refuse ungranted ones.
//!
//! # Examples
//!
//! ```no_run
//! use nimbus_core::session_manager::SessionManager;
//! use std::path::PathBuf;
//!
//! # async fn example() -> anyhow::Result<()> {
//! let manager = SessionManager::new(SessionManager::default_root()?);
//! let session = manager.session("alice", &[PathBuf::from("/srv/vaults/notes.toml")])?;
//! let mut app = session.lock().await;
//! app.select("notes".to_string())?;
//! # Ok(())
//! # }
//! ```

use anyhow::{Result, anyhow};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::sync::{Mutex as AsyncMutex, MutexGuard};

use crate::app::{App, AppHandle};

/// Longest identity name accepted, in bytes, so the resulting path stays well under common
/// per-component limits even with the session and local directories below it.
pub const MAX_IDENTITY_LEN: usize = 64;

/// Creates `dir` and its missing parents, and keeps it private to the owning user: `0700` on
/// Unix, so one identity's session state and private local files aren't readable by other local
/// users. On Windows the per-user profile already restricts it, so only parent creation is left.
///
/// Each missing level is created with mode `0700` by `mkdir` itself, so a new directory is never
/// briefly world-readable and no follow-up `chmod` walks a path that could have been swapped for
/// a symlink. An existing final directory is still hardened to `0700` (the documented privacy
/// rule): on Linux and macOS through a no-follow directory handle with per-architecture flags,
/// on other Unix with a symlink metadata check before opening (best effort).
pub(crate) fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        create_missing_private_dirs(dir)?;
        ensure_private_dir(dir)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

#[cfg(unix)]
fn create_private_dir_mode(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(dir)
}

/// Creates only the missing ancestors of `dir`, each `0700` at creation time. Existing
/// directories are left alone: `create_private_dir` hardens the final one separately, and
/// parents may predate this user's session.
#[cfg(unix)]
fn create_missing_private_dirs(dir: &Path) -> std::io::Result<()> {
    let mut missing: Vec<&Path> = dir
        .ancestors()
        .take_while(|d| !d.as_os_str().is_empty() && !d.exists())
        .collect();
    missing.reverse();
    for level in missing {
        match create_private_dir_mode(level) {
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            result => result?,
        }
    }
    Ok(())
}

/// Opens `dir` itself without following a symlink in the last component, then checks or sets
/// its mode on that handle. The path-based `chmod` this replaces could follow a symlink planted
/// at `dir` and change an unrelated directory's permissions.
#[cfg(unix)]
fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let handle = nimbus_vault::fsutil::open_directory_nofollow(dir)?;
    let meta = handle.metadata()?;
    if !meta.is_dir() {
        return Err(std::io::Error::other(format!(
            "{} is not a directory",
            dir.display()
        )));
    }
    if meta.permissions().mode() & 0o777 != 0o700 {
        handle.set_permissions(std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Windows reserved device names (case-insensitive, including a dotted extension). Used as a
/// directory name they are refused or behave specially on Windows.
const WINDOWS_RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Checks that `name` is safe to use as one directory component under the users root, and
/// explains the rule in plain language when it isn't. See the module docs for the exact rules.
pub fn validate_identity(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(anyhow!("identity name must not be empty"));
    }
    if name.len() > MAX_IDENTITY_LEN {
        return Err(anyhow!(
            "identity name is too long ({} bytes; the limit is {MAX_IDENTITY_LEN})",
            name.len()
        ));
    }
    let mut chars = name.chars();
    let first = chars.next().unwrap_or('\0');
    if !first.is_ascii_alphanumeric() {
        return Err(anyhow!(
            "identity name must start with an ASCII letter or digit (got '{name}')"
        ));
    }
    if let Some(bad) = name
        .chars()
        .find(|c| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
    {
        return Err(anyhow!(
            "identity name contains a character that is not allowed: {bad:?} \
             (use ASCII letters, digits, '-', '_' and '.')"
        ));
    }
    if name.ends_with('.') {
        return Err(anyhow!(
            "identity name must not end with '.' (got '{name}')"
        ));
    }
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    if WINDOWS_RESERVED.contains(&stem.as_str()) {
        return Err(anyhow!(
            "identity name '{name}' is a reserved device name on Windows"
        ));
    }
    Ok(())
}

/// ASCII case-insensitive key for comparing identity names. [`validate_identity`] accepts only
/// ASCII letters, digits, `-`, `_` and `.`, so this is exactly the equality a case-insensitive
/// filesystem (Windows, default macOS) applies to identity directory names.
///
/// Identity names themselves are compared case-sensitively (see the module docs), but this key
/// is shared by every place that registers a set of identities — [`SessionManager`], the
/// daemon's `[auth]` users and `[access]` keys — so a case-differing collision is rejected the
/// same way on every platform.
pub fn identity_collision_key(name: &str) -> String {
    name.to_ascii_lowercase()
}

/// Owns the map from authenticated identity to its single-user [`UserSession`]. Cheap to share
/// through an `Arc`; each session has its own lock so different identities don't contend.
#[derive(Debug)]
pub struct SessionManager {
    users_root: PathBuf,
    sessions: Mutex<HashMap<String, Arc<UserSession>>>,
}

/// One identity's single-user session: its own [`App`] behind its own lock, plus a lock-free
/// [`AppHandle`] for reads that should not wait behind a write.
#[derive(Debug)]
pub struct UserSession {
    identity: String,
    state_path: PathBuf,
    local_root: PathBuf,
    app: AsyncMutex<App>,
    handle: AppHandle,
}

impl SessionManager {
    /// A manager that keeps each identity's state and private local vault under `users_root`.
    /// Typical layout: `<state>/nimbus/users`, giving `<state>/nimbus/users/<identity>/session.toml`
    /// and `<state>/nimbus/users/<identity>/local`.
    pub fn new(users_root: PathBuf) -> Self {
        SessionManager {
            users_root,
            sessions: Mutex::new(HashMap::new()),
        }
    }

    /// The platform state directory's `nimbus/users` folder (else the local data directory).
    /// Used by servers that don't configure a separate root.
    pub fn default_root() -> Result<PathBuf> {
        dirs::state_dir()
            .or_else(dirs::data_local_dir)
            .map(|dir| dir.join("nimbus").join("users"))
            .ok_or_else(|| {
                anyhow!("no state or local data directory on this system; can't keep user sessions")
            })
    }

    pub fn users_root(&self) -> &Path {
        &self.users_root
    }

    /// Opens or reuses the session for `identity`, opening only `vault_configs` (plus the
    /// private `LOCAL` vault) the first time. Grants are fixed for the lifetime of the returned
    /// session; see the module docs.
    ///
    /// An identity that differs only in case from an open session or an existing entry under
    /// the users root is rejected before any directory is created; the same spelling returns the
    /// existing session.
    pub fn session(&self, identity: &str, vault_configs: &[PathBuf]) -> Result<Arc<UserSession>> {
        validate_identity(identity)?;
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = sessions.get(identity) {
            return Ok(existing.clone());
        }
        self.check_identity_collision(&sessions, identity)?;

        let user_dir = self.users_root.join(identity);
        let state_path = user_dir.join("session.toml");
        let local_root = user_dir.join("local");
        let app = App::open_user_session(state_path.clone(), local_root.clone(), vault_configs)
            .map_err(|e| anyhow!("opening session for identity '{identity}': {e}"))?;
        let handle = app.handle();
        let session = Arc::new(UserSession {
            identity: identity.to_string(),
            state_path,
            local_root,
            app: AsyncMutex::new(app),
            handle,
        });
        sessions.insert(identity.to_string(), session.clone());
        Ok(session)
    }

    /// The directory this manager uses for `identity`, after validating the name and refusing
    /// a case-insensitive collision with an open session or existing users-root entry.
    pub fn user_dir(&self, identity: &str) -> Result<PathBuf> {
        validate_identity(identity)?;
        let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        self.check_identity_collision(&sessions, identity)?;
        Ok(self.users_root.join(identity))
    }

    /// Refuses `identity` when it differs only in case from an open session or from an existing
    /// entry under the users root, so two identities can never share a directory on a
    /// case-insensitive filesystem. The caller holds the sessions lock.
    fn check_identity_collision(
        &self,
        sessions: &HashMap<String, Arc<UserSession>>,
        identity: &str,
    ) -> Result<()> {
        let key = identity_collision_key(identity);
        if let Some(existing) = sessions.values().find(|session| {
            session.identity != identity && identity_collision_key(&session.identity) == key
        }) {
            return Err(anyhow!(
                "identity '{identity}' differs only in case from the existing identity '{}'; \
                 identity names must be unique even on case-insensitive filesystems",
                existing.identity
            ));
        }
        if let Some(existing) = Self::case_colliding_entry(&self.users_root, identity, &key)? {
            return Err(anyhow!(
                "identity '{identity}' differs only in case from the existing entry \
                 '{existing}' under {}; identity names must be unique even on case-insensitive \
                 filesystems",
                self.users_root.display()
            ));
        }
        Ok(())
    }

    /// The name of an entry directly under `users_root` that differs from `identity` only in
    /// case. An exact match is allowed: it belongs to the same identity and is reopened. A
    /// missing `users_root` has no entries.
    fn case_colliding_entry(
        users_root: &Path,
        identity: &str,
        key: &str,
    ) -> Result<Option<String>> {
        let entries = match std::fs::read_dir(users_root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(anyhow!(
                    "reading users directory {}: {error}",
                    users_root.display()
                ));
            }
        };
        let mut collisions = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| {
                anyhow!("reading an entry of {}: {error}", users_root.display())
            })?;
            if let Some(name) = entry.file_name().to_str()
                && name != identity
                && identity_collision_key(name) == key
            {
                collisions.push(name.to_string());
            }
        }
        collisions.sort();
        Ok(collisions.into_iter().next())
    }

    /// Identities that have an open session in this manager, sorted.
    pub fn identities(&self) -> Vec<String> {
        let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let mut names: Vec<String> = sessions.keys().cloned().collect();
        names.sort();
        names
    }
}

impl UserSession {
    pub fn identity(&self) -> &str {
        &self.identity
    }

    /// Where this user's session file lives (`<users-root>/<identity>/session.toml`).
    pub fn state_path(&self) -> &Path {
        &self.state_path
    }

    /// This user's private `LOCAL` vault root (`<users-root>/<identity>/local`).
    pub fn local_root(&self) -> &Path {
        &self.local_root
    }

    /// The lock-free handle on this user's opened vaults and local roots, for reads or
    /// transfers that should not take the session position lock.
    pub fn handle(&self) -> AppHandle {
        self.handle.clone()
    }

    /// Locks this user's [`App`], serialising positional and registry changes for this
    /// identity only. Other identities' sessions have their own locks.
    pub async fn lock(&self) -> MutexGuard<'_, App> {
        self.app.lock().await
    }

    /// Runs `f` with this user's locked [`App`].
    pub async fn with_app<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&mut App) -> R,
    {
        let mut app = self.lock().await;
        f(&mut app)
    }
}

#[cfg(test)]
#[path = "tests/session_manager.rs"]
mod tests;
