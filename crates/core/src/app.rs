use anyhow::{Result, anyhow};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use bytes::Bytes;
use nimbus_vault::{
    config::{ConfigAdvisory, OriginConfig},
    error::VaultError,
    object::{Metadata, Object, ObjectId},
    origin::{ByteStream, StorageLocation},
    vault::{SyncOptions, SyncReport, Vault},
};
use std::path::{Component, Path, PathBuf};

use crate::config::CliConfig;
use crate::progress::{Progress, TransferEvent};

mod vault_management;
pub use vault_management::VaultRegistration;

mod exact_transfer;
pub use exact_transfer::{TransferMode, destination_name_key};

mod jobs;

mod shared;
use shared::Shared;
pub use shared::{
    AppHandle, RegistrationId, VaultRef, WriteGate, is_stale_registration, stale_registration_name,
};

mod snapshot;
use snapshot::{Snapshot, move_removal_failed, remove_copied, rename_removal_failed};

const APP_ROOT_ID: &str = "#APP_ROOT#";
const LOCAL_VAULT_NAME: &str = "LOCAL";

#[derive(Serialize, Deserialize, Default)]
struct SavedState {
    vault_configs: HashMap<String, PathBuf>,
    /// The vault and directory the last session ended in, so a one-shot `nimbus ls` picks up
    /// where the previous `nimbus cd docs` left off. Defaulted so state files written before
    /// these existed still load.
    #[serde(default)]
    current_vault: Option<String>,
    #[serde(default)]
    cwd_path: Option<PathBuf>,
}

#[derive(Debug)]
pub struct App {
    /// The opened vaults and local-vault roots, shared with every [`AppHandle`] cloned from
    /// this app so read and transfer operations don't need the session's position.
    shared: Arc<Shared>,
    vault_configs: HashMap<String, PathBuf>,
    cwd: ObjectId,
    cwd_path: PathBuf,
    current_vault: Option<String>,
    /// Where [`Self::save`] persists the vault registry. A field rather than a constant so
    /// tests can point it at a scratch file instead of clobbering the real session state.
    state_path: PathBuf,
    /// The vault and directory read back from the state file, waiting for
    /// [`Self::restore_session`] to await its way there. Taken once it has been applied.
    saved_session: Option<(String, PathBuf)>,
    /// Vaults this session registered or forgot. [`Self::save`] applies only these to the
    /// registry it finds on disk, so another CLI/TUI session's changes made in the meantime
    /// survive: neither can drop a vault the other added, or bring back one it forgot.
    registered: HashSet<String>,
    forgotten: HashSet<String>,
    /// Warnings and notes not yet taken by the frontend; see [`Self::take_warnings`].
    warnings: Vec<String>,
}

/// What [`App::migrate_legacy_session`] found at the legacy (temp-dir) session path.
#[derive(Debug, Clone, PartialEq, Eq)]
enum LegacySession {
    /// No legacy file: nothing to do.
    None,
    /// The legacy file was moved to the new path.
    Moved,
    /// Both existed: the new file wins and the legacy one is left alone.
    KeptNew,
    /// The legacy file isn't plainly this user's own (the reason says why), so it was left
    /// untouched and not imported.
    Refused(String),
}

/// What [`App::save_edit`] did.
#[derive(Debug, Clone)]
pub enum SaveOutcome {
    /// The edit was written back. `baseline` is the object as it is in the vault right after the
    /// write, read with the write gate still held so no other writer can land in between.
    Saved { baseline: Object },
    /// The object changed in the vault after the edit began, so the edit was **not** written.
    /// The edited copy is still wherever the caller put it.
    ChangedMeanwhile,
}

/// Where a resolved `cp`/`mv` destination points.
enum Destination {
    /// An existing directory: the object lands inside it, keeping its name.
    Into(ObjectId),
    /// A path that doesn't exist yet: the object lands in this parent under this new name.
    As(ObjectId, String),
}

/// What [`App::copy_or_clean_up`] wrote: the top placed object, the source snapshot it copied
/// (including each child leaf's refreshed metadata), and whether something was already at the
/// destination under that name. A cancellation cleanup only removes the new object when it
/// didn't replace something that was there before; a move removes the source from the snapshot
/// so later source changes are kept and reported.
struct Copied {
    object: Object,
    existed: bool,
    snapshot: Snapshot,
}

/// Whether the caller uses a CLI-resolved placement or asks for an exact check immediately
/// before the first write. A snapshot can take time, so the file manager checks again afterward.
enum Placement<'a> {
    Resolved {
        existed: bool,
    },
    Verify {
        replace_file: bool,
        shown: &'a Path,
        /// A rename must not treat the source object itself as a target clash when only its
        /// spelling changes case on a case-folding platform.
        ignore_source: bool,
    },
}

impl Default for App {
    fn default() -> Self {
        App {
            shared: Arc::new(Shared::default()),
            vault_configs: HashMap::new(),
            cwd: ObjectId::from(APP_ROOT_ID),
            cwd_path: PathBuf::from("/"),
            current_vault: None,
            // No migration here, and no fallback: on a system with no state or data directory
            // the path is empty, and `save` fails instead of writing somewhere unexpected.
            state_path: Self::session_path(dirs::state_dir(), dirs::data_local_dir())
                .unwrap_or_default(),
            saved_session: None,
            registered: HashSet::new(),
            forgotten: HashSet::new(),
            warnings: Vec::new(),
        }
    }
}

impl App {
    /// An empty session that saves its registry at an explicit path. Frontends with an isolated
    /// workspace can use this without changing the default registry used by other processes.
    pub fn with_session_file(state_path: PathBuf) -> Self {
        Self {
            state_path,
            ..Self::default()
        }
    }

    /// An unsaved session holding `vaults` under their own names, with no local vault and the
    /// session file at `state_path`. For embedders and tests that already have opened vaults
    /// (for example a custom origin) instead of config files on disk. Saving writes the session
    /// position but leaves the registry as it is on disk, because these vaults have no config
    /// paths to register.
    pub fn with_vaults(
        state_path: PathBuf,
        vaults: impl IntoIterator<Item = Vault>,
    ) -> Result<Self> {
        let mut opened: HashMap<String, Vault> = HashMap::new();
        for vault in vaults {
            let name = vault.get_name().clone();
            if opened.insert(name.clone(), vault).is_some() {
                return Err(anyhow!("two vaults are named '{name}'"));
            }
        }
        Ok(App {
            shared: Arc::new(Shared::new(opened)),
            state_path,
            ..Self::default()
        })
    }

    /// Builds one user's server-side session from explicit vault config paths and a private
    /// local-vault root. Unlike [`Self::init`] it never reads the process's `CliConfig` or
    /// `$HOME`: `LOCAL` is rooted at `local_root`, and only `vault_configs` are opened. Used by
    /// [`crate::session_manager::SessionManager`] so each identity has its own state file,
    /// local vault and opened vault set.
    pub(crate) fn open_user_session(
        state_path: PathBuf,
        local_root: PathBuf,
        vault_configs: &[PathBuf],
    ) -> Result<Self> {
        let user_dir = state_path
            .parent()
            .ok_or_else(|| anyhow!("the session path {} has no directory", state_path.display()))?;
        crate::session_manager::create_private_dir(user_dir).map_err(|e| {
            anyhow!(
                "couldn't create this user's session directory {}: {e}",
                user_dir.display()
            )
        })?;
        crate::session_manager::create_private_dir(&local_root).map_err(|e| {
            anyhow!(
                "couldn't create this user's local vault directory {}: {e}",
                local_root.display()
            )
        })?;
        let canonical = local_root.canonicalize().map_err(|e| {
            anyhow!(
                "couldn't resolve this user's local vault directory {}: {e}",
                local_root.display()
            )
        })?;

        let mut opened: HashMap<String, Vault> = HashMap::new();
        let mut registered: HashMap<String, PathBuf> = HashMap::new();
        for path in vault_configs {
            let vault = Vault::new(path.clone()).map_err(|e| {
                anyhow!(
                    "couldn't open vault config {} for this session: {e}",
                    path.display()
                )
            })?;
            let name = vault.get_name().clone();
            if name.eq_ignore_ascii_case(LOCAL_VAULT_NAME) {
                return Err(anyhow!(
                    "vault config {} claims the reserved name '{LOCAL_VAULT_NAME}'",
                    path.display()
                ));
            }
            if opened.insert(name.clone(), vault).is_some() {
                return Err(anyhow!(
                    "two vault configs are named '{name}': {} is the second",
                    path.display()
                ));
            }
            registered.insert(name, path.canonicalize().unwrap_or_else(|_| path.clone()));
        }

        let origin = OriginConfig::Fs { root: canonical }.build()?;
        let local = Vault::from_parts(
            String::from(LOCAL_VAULT_NAME),
            Arc::from(origin),
            ObjectId::from("/"),
        )?;
        opened.insert(String::from(LOCAL_VAULT_NAME), local);

        // This user's own state file may remember a position, but never the vault registry:
        // the granted configs are the authority for what the session may open. Ignore a saved
        // position for a vault that isn't granted now so a revoked grant can't even name it.
        let mut warnings = Vec::new();
        let saved = Self::load_state(&state_path, &mut warnings)?;
        let saved_session = saved.current_vault.and_then(|vault| {
            opened
                .contains_key(&vault)
                .then(|| (vault, saved.cwd_path.unwrap_or_else(|| PathBuf::from("/"))))
        });

        Ok(App {
            shared: Arc::new(Shared::new(opened)),
            vault_configs: registered,
            cwd: ObjectId::from(APP_ROOT_ID),
            cwd_path: PathBuf::from("/"),
            current_vault: None,
            state_path,
            saved_session,
            registered: HashSet::new(),
            forgotten: HashSet::new(),
            warnings,
        })
    }

    /// Where [`Self::save`] writes this session's state file.
    pub fn state_path(&self) -> &Path {
        &self.state_path
    }

    pub fn pwd(&self) -> String {
        self.cwd_path.to_string_lossy().to_string()
    }
    pub fn current_vault(&self) -> Option<String> {
        self.current_vault.clone()
    }
    /// Where this system's session file lives (see [`Self::session_path`]), for a frontend that
    /// keeps its own state beside it, such as nimbus-gui's window layout. The same rules as the
    /// session itself, so both follow `$XDG_STATE_HOME` and land in one directory.
    pub fn session_file() -> Result<PathBuf> {
        Self::session_path(dirs::state_dir(), dirs::data_local_dir())
    }

    /// Where the session file lives: `nimbus/session.toml` under the platform's state
    /// directory, else its local data directory (macOS and Windows have no state directory).
    /// `dirs::state_dir` honours `$XDG_STATE_HOME` on Linux. Never the temp directory, which
    /// the system may clear: with neither directory there is no session to keep.
    fn session_path(
        state_dir: Option<PathBuf>,
        data_local_dir: Option<PathBuf>,
    ) -> Result<PathBuf> {
        state_dir
            .or(data_local_dir)
            .map(|dir| dir.join("nimbus").join("session.toml"))
            .ok_or_else(|| {
                anyhow!("no state or local data directory on this system; can't keep a session")
            })
    }

    /// Where an older version may have left the session file: `<temp>/nimbus/session.toml`,
    /// which it used only on systems with no state directory. With a state directory (every
    /// Linux system) no older version ever wrote there, so there is nothing to migrate and the
    /// temp directory is not looked at: any file there was put there by someone else.
    fn legacy_session_path(state_dir: Option<&Path>, temp_dir: &Path) -> Option<PathBuf> {
        match state_dir {
            Some(_) => None,
            None => Some(temp_dir.join("nimbus").join("session.toml")),
        }
    }

    /// Moves a session file left at `legacy` by an older version to `new`.
    ///
    /// `legacy` sits in the shared temp directory, where any local user can create files, so it
    /// is imported only if it is plainly this user's own (see [`Self::check_legacy_session`]);
    /// otherwise it is left untouched and reported as [`LegacySession::Refused`]. A session
    /// file names config files whose commands run as the user, so importing a planted one would
    /// run someone else's commands.
    ///
    /// One rule when both exist: the new file wins, and the legacy one is left exactly as it
    /// is ([`LegacySession::KeptNew`]), so nothing a newer run saved is ever overwritten.
    /// The move never leaves a half-written `new`: a plain `rename`, or, when the temp
    /// directory is another filesystem, an atomic copy (a temp file beside `new`, then a
    /// rename) followed by removing the legacy file. Either way `new` ends up `0600`, like
    /// every session save.
    fn migrate_legacy_session(new: &Path, legacy: &Path) -> std::io::Result<LegacySession> {
        // `symlink_metadata`, so a dangling symlink still counts as present and gets refused.
        if std::fs::symlink_metadata(legacy).is_err() {
            return Ok(LegacySession::None);
        }
        let state_dir = new
            .parent()
            .ok_or_else(|| std::io::Error::other("the session path has no directory"))?;
        std::fs::create_dir_all(state_dir)?;
        if let Err(reason) = Self::check_legacy_session(legacy, state_dir) {
            return Ok(LegacySession::Refused(reason));
        }
        if new.exists() {
            return Ok(LegacySession::KeptNew);
        }
        if std::fs::rename(legacy, new).is_ok() {
            Self::make_private(new)?;
        } else {
            let bytes = std::fs::read(legacy)?;
            nimbus_vault::fsutil::atomic_write(new, &bytes, Some(0o600))?;
            std::fs::remove_file(legacy)?;
        }
        Ok(LegacySession::Moved)
    }

    /// Whether the legacy session file is one this user could have written and no one else
    /// could have changed: on Unix, it and its `nimbus` directory must be a regular file and a
    /// real directory (no symlinks: nothing is followed), owned by the owner of `state_dir`
    /// (the directory this user just created), and not writable by group or others. On other
    /// systems the temp directory is per-user, so there is nothing to check.
    fn check_legacy_session(legacy: &Path, state_dir: &Path) -> Result<(), String> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let owner = std::fs::metadata(state_dir)
                .map_err(|e| format!("can't read {}: {e}", state_dir.display()))?
                .uid();
            let parent = legacy
                .parent()
                .ok_or_else(|| format!("{} has no directory", legacy.display()))?;
            Self::check_owned_entry(parent, true, owner)?;
            Self::check_owned_entry(legacy, false, owner)?;
        }
        #[cfg(not(unix))]
        let _ = (legacy, state_dir);
        Ok(())
    }

    /// One step of [`Self::check_legacy_session`]: `path`, not followed if it is a symlink, is
    /// a directory (`dir`) or a regular file, owned by `owner`, and not group- or
    /// world-writable. The error says which of these failed.
    #[cfg(unix)]
    fn check_owned_entry(path: &Path, dir: bool, owner: u32) -> Result<(), String> {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::symlink_metadata(path)
            .map_err(|e| format!("can't read {}: {e}", path.display()))?;
        let kind_ok = if dir {
            meta.file_type().is_dir()
        } else {
            meta.file_type().is_file()
        };
        if !kind_ok {
            let wanted = if dir { "a directory" } else { "a regular file" };
            return Err(format!("{} is not {wanted}", path.display()));
        }
        if meta.uid() != owner {
            return Err(format!(
                "{} is owned by uid {}, not you (uid {owner})",
                path.display(),
                meta.uid()
            ));
        }
        if meta.mode() & 0o022 != 0 {
            return Err(format!(
                "{} is writable by other users (mode {:o})",
                path.display(),
                meta.mode() & 0o777
            ));
        }
        Ok(())
    }

    /// Sets `path` to `0600` (Unix only): a renamed file keeps whatever mode it had.
    fn make_private(path: &Path) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        #[cfg(not(unix))]
        let _ = path;
        Ok(())
    }

    /// The session file for this run, after moving a legacy one into place where there can be
    /// one. Logs one line about what happened to a legacy file; a refused or failed move only
    /// warns, and the session then starts from whatever is at the new path.
    fn init_session_path(warnings: &mut Vec<String>) -> Result<PathBuf> {
        let state_dir = dirs::state_dir();
        let legacy = Self::legacy_session_path(state_dir.as_deref(), &std::env::temp_dir());
        let path = Self::session_path(state_dir, dirs::data_local_dir())?;
        if let Some(legacy) = legacy {
            let outcome = Self::migrate_legacy_session(&path, &legacy);
            warnings.extend(Self::describe_migration(&path, &legacy, outcome));
        }
        Ok(path)
    }

    /// The one line worth reporting about what happened to a legacy session file, if any.
    fn describe_migration(
        path: &Path,
        legacy: &Path,
        outcome: std::io::Result<LegacySession>,
    ) -> Option<String> {
        match outcome {
            Ok(LegacySession::None) => None,
            Ok(LegacySession::Moved) => Some(format!(
                "NOTE: moved the session file from {} to {}",
                legacy.display(),
                path.display()
            )),
            Ok(LegacySession::KeptNew) => Some(format!(
                "NOTE: ignoring the old session file {}: {} is the one in use (delete the old \
                 one to silence this)",
                legacy.display(),
                path.display()
            )),
            Ok(LegacySession::Refused(reason)) => Some(format!(
                "WARNING: not importing the old session file {}: {reason}. It was left as it \
                 is; this session starts without it",
                legacy.display()
            )),
            Err(e) => Some(format!(
                "WARNING: couldn't move the session file from {} to {}: {e}",
                legacy.display(),
                path.display()
            )),
        }
    }
    pub fn init() -> Result<Self> {
        let cli_config = CliConfig::load()?;
        let mut warnings = Vec::new();
        let state_path = Self::init_session_path(&mut warnings)?;
        let saved = Self::load_state(&state_path, &mut warnings)?;
        Self::from_state(cli_config, state_path, saved, warnings)
    }

    /// Builds the session from an already-loaded CLI config and saved state. Kept separate from
    /// [`Self::init`] so tests can exercise startup with explicit configs and state files
    /// without touching process-wide environment variables.
    fn from_state(
        cli_config: CliConfig,
        state_path: PathBuf,
        saved: SavedState,
        mut warnings: Vec<String>,
    ) -> Result<Self> {
        let saved_session = saved
            .current_vault
            .map(|vault| (vault, saved.cwd_path.unwrap_or_else(|| PathBuf::from("/"))));

        let vault_configs = saved.vault_configs;
        let mut vaults = Self::open_vaults(&vault_configs, &mut warnings);

        // A saved registry may carry its own LOCAL config; only fall back to CliConfig's local
        // path when no LOCAL vault was opened from the registry. The root used for put/get and
        // local_vault_directory comes from whichever LOCAL vault is inserted, never from a
        // separately cached CliConfig value.
        if cli_config.default_local_vault && !vaults.contains_key(LOCAL_VAULT_NAME) {
            let root = cli_config.local_path();
            root.canonicalize()
                .map_err(|e| anyhow!("LOCAL VAULT ROOT IS INVALID: {}", e))?;
            let origin_config = OriginConfig::Fs { root };
            let origin = origin_config.build()?;
            let vault = Vault::from_parts(
                String::from(LOCAL_VAULT_NAME),
                Arc::from(origin),
                ObjectId::from("/"),
            )?;
            vaults.insert(String::from(LOCAL_VAULT_NAME), vault);
        }

        Ok(App {
            shared: Arc::new(Shared::new(vaults)),
            vault_configs,
            cwd: ObjectId::from(APP_ROOT_ID),
            cwd_path: PathBuf::from("/"),
            current_vault: None,
            state_path,
            saved_session,
            registered: HashSet::new(),
            forgotten: HashSet::new(),
            warnings,
        })
    }
    /// Opens every vault in the registry, warning about — and skipping — the ones whose config
    /// doesn't build right now.
    ///
    /// The registry itself is left alone (it's borrowed, not consumed) on purpose: a config
    /// can be unbuildable *temporarily*, e.g. an `[origin_config.auth]` whose `token_env`
    /// isn't exported in this shell. Dropping the entry would have the next [`Self::save`]
    /// unregister the vault for good over that.
    /// The warnings worth a client's attention among the advisories `vault` gathered when it
    /// was opened from `path`: an exposed key file. Being encrypted is expected here (the
    /// client is where the key belongs), so that one isn't shown.
    fn vault_warnings(path: &Path, vault: &Vault) -> Vec<String> {
        vault
            .advisories()
            .iter()
            .filter(|advisory| !matches!(advisory, ConfigAdvisory::Encrypted))
            .map(|advisory| format!("WARNING: {}: {advisory}", path.display()))
            .collect()
    }

    /// Opens every vault in the registry, adding to `warnings` the ones whose config doesn't
    /// build right now (they're skipped) and what the ones that did build have to say.
    fn open_vaults(
        registry: &HashMap<String, PathBuf>,
        warnings: &mut Vec<String>,
    ) -> HashMap<String, Vault> {
        let mut vaults = HashMap::new();
        for (name, cfg_path) in registry {
            match Vault::new(cfg_path.clone()) {
                Ok(vault) => {
                    warnings.extend(Self::vault_warnings(cfg_path, &vault));
                    vaults.insert(name.clone(), vault);
                }
                Err(e) => warnings.push(format!(
                    "WARNING: vault '{name}' ({}) can't be opened, so it won't be usable this \
                     session: {e}",
                    cfg_path.display()
                )),
            }
        }
        vaults
    }

    /// Takes the warnings and notes gathered since the last call: from loading the session
    /// and opening vaults ([`Self::init`]), restoring the session, and registering vaults.
    /// The core never prints them itself; the CLI prints them and the TUI shows them in its
    /// status bar, where a line written to the terminal would be painted over.
    pub fn take_warnings(&mut self) -> Vec<String> {
        std::mem::take(&mut self.warnings)
    }

    pub fn save(&self) -> Result<()> {
        // A session that was read back but never restored (an embedder that skips
        // `restore_session` and starts at the root) is written out unchanged rather than
        // overwritten with that root.
        let (current_vault, cwd_path) = match &self.saved_session {
            Some((vault, path)) => (Some(vault.clone()), path.clone()),
            None => (self.current_vault.clone(), self.cwd_path.clone()),
        };
        // Merge into whatever is on disk now rather than overwriting it: another session may
        // have registered or forgotten vaults since this one started. Only if the file can't
        // be read does this session's whole view get written out.
        let vault_configs = match Self::read_state(&self.state_path) {
            Ok(Some(on_disk)) => {
                let mut merged = on_disk.vault_configs;
                for name in &self.forgotten {
                    merged.remove(name);
                }
                for name in &self.registered {
                    if let Some(path) = self.vault_configs.get(name) {
                        merged.insert(name.clone(), path.clone());
                    }
                }
                merged
            }
            _ => self.vault_configs.clone(),
        };
        let state = SavedState {
            vault_configs,
            current_vault,
            cwd_path: Some(cwd_path),
        };
        // Atomic, so a crash mid-save can't leave a truncated file that stops the next start;
        // 0600, because it maps names to configs that may sit next to credentials.
        nimbus_vault::fsutil::atomic_write(
            &self.state_path,
            toml::to_string_pretty(&state)?.as_bytes(),
            Some(0o600),
        )?;
        Ok(())
    }

    /// Reads the state file: `Ok(None)` when there is none yet, an error when it exists but
    /// can't be read or parsed.
    fn read_state(path: &Path) -> Result<Option<SavedState>> {
        match std::fs::read_to_string(path) {
            Ok(raw) => Ok(Some(nimbus_vault::parse::parse_toml(&raw, path)?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// [`Self::read_state`] for startup. A file that exists but doesn't parse (left truncated
    /// by an older version, or edited by hand) is moved aside to `<name>.bak` with a warning,
    /// and the session starts fresh, instead of every command failing until it's fixed by hand.
    fn load_state(path: &Path, warnings: &mut Vec<String>) -> Result<SavedState> {
        match Self::read_state(path) {
            Ok(saved) => Ok(saved.unwrap_or_default()),
            Err(e)
                if e.downcast_ref::<nimbus_vault::parse::ConfigParseError>()
                    .is_some() =>
            {
                let mut backup = path.as_os_str().to_owned();
                backup.push(".bak");
                let backup = PathBuf::from(backup);
                std::fs::rename(path, &backup)?;
                warnings.push(format!(
                    "WARNING: {} couldn't be read ({e}); moved it to {} and started a new session",
                    path.display(),
                    backup.display()
                ));
                Ok(SavedState::default())
            }
            Err(e) => Err(e),
        }
    }

    /// Re-enters the vault and directory the previous session ended in.
    ///
    /// Separate from [`Self::init`] because resolving a directory has to reach the origin,
    /// which a sync constructor can't await. A vault or path that no longer resolves isn't an
    /// error — the session just starts at the vault's root, or at the app root.
    pub async fn restore_session(&mut self) -> Result<()> {
        let Some((vault_name, path)) = self.saved_session.clone() else {
            return Ok(());
        };
        if let Err(e) = self.select(vault_name.clone()) {
            self.warnings.push(format!(
                "WARNING: couldn't restore the previous session: {e}"
            ));
            // A vault that's still *registered* keeps its saved position: `select` only sees
            // the vaults that opened, so this is also what a config that failed to build this
            // run looks like (a `token_env` that isn't exported in this shell). Clearing it
            // would have `save` reset you to the root over a failure that's temporary — the
            // same reason `open_vaults` leaves the registry alone. A vault that isn't
            // registered at all really is gone, so let the position go with it rather than
            // warn about it on every run.
            if !self.vault_configs.contains_key(&vault_name) {
                self.saved_session = None;
            }
            return Ok(());
        }
        self.saved_session = None;
        // `select` already put us at the vault's root, so a directory that has since been
        // moved or deleted leaves us somewhere valid.
        if let Err(e) = self.cd(Some(path.to_string_lossy().into_owned())).await {
            self.warnings.push(format!(
                "WARNING: couldn't return to '{}': {e}",
                path.display()
            ));
        }
        Ok(())
    }

    pub async fn cd(&mut self, path: Option<String>) -> Result<()> {
        let Some(path) = path else {
            self.cwd = ObjectId::from(APP_ROOT_ID);
            self.cwd_path = PathBuf::from("/");
            self.current_vault = None;
            return Ok(());
        };
        if self.current_vault.is_none() {
            let path_buf = PathBuf::from(&path);
            let mut components = path_buf.components();
            let Some(vault_name) = components.next() else {
                return Err(anyhow!("INVALID PATH PROVIDED FOR 'cd'"));
            };
            let Some(vault_name) = vault_name.as_os_str().to_str() else {
                return Err(anyhow!("INVALID PATH PROVIDED FOR 'cd'"));
            };
            self.select(String::from(vault_name))?;

            let remaining_path: PathBuf = components.collect();
            if remaining_path.as_os_str().is_empty() {
                return Ok(());
            }
            let path_buf = remaining_path.to_string_lossy().into_owned();
            return Box::pin(self.cd(Some(path_buf))).await;
        }

        let Some(current_vault) = &self.current_vault else {
            return Err(anyhow!("ERROR: CURRENT VAULT DOESN'T EXIST"));
        };
        let Some(vault) = self.shared.vault(current_vault) else {
            return Err(anyhow!("ERROR: CURRENT VAULT DOESN'T EXIST"));
        };

        let new_path = Self::resolve_relative(&self.cwd_path, path.as_ref());
        let dir = vault.find(new_path.clone()).await?;

        self.cwd = dir;
        self.cwd_path = new_path;
        Ok(())
    }

    /// Returns candidate completions for a partial `cd` argument: vault names when no
    /// vault is selected yet (or the vault's directories once a vault name and `/` have
    /// been typed), otherwise the current directory's subdirectories.
    pub async fn cd_completions(&self, word: &str) -> Vec<String> {
        match &self.current_vault {
            None => match word.split_once('/') {
                None => {
                    let mut names: Vec<String> = self
                        .vault_names()
                        .into_iter()
                        .filter(|name| name.starts_with(word))
                        .collect();
                    names.sort();
                    names
                }
                Some((vault_name, rest)) => {
                    let Some(vault) = self.shared.vault(vault_name) else {
                        return Vec::new();
                    };
                    Self::list_branch_names(&vault, Path::new("/"), rest)
                        .await
                        .into_iter()
                        .map(|name| format!("{}/{}", vault_name, name))
                        .collect()
                }
            },
            Some(vault_name) => {
                let Some(vault) = self.shared.vault(vault_name) else {
                    return Vec::new();
                };
                Self::list_branch_names(&vault, &self.cwd_path, word).await
            }
        }
    }

    /// Lists the subdirectory names of the directory addressed by `word`'s path segment
    /// (relative to `base`), filtered by the trailing partial name segment.
    async fn list_branch_names(vault: &Vault, base: &Path, word: &str) -> Vec<String> {
        let (dir_segment, name_prefix) = match word.rsplit_once('/') {
            Some((dir, name)) => (dir, name),
            None => ("", word),
        };
        let target_path = Self::resolve_relative(base, dir_segment);
        let Ok(dir_id) = vault.find(target_path).await else {
            return Vec::new();
        };
        let Ok(children) = vault.list(&dir_id).await else {
            return Vec::new();
        };
        let prefix = if dir_segment.is_empty() {
            String::new()
        } else {
            format!("{}/", dir_segment)
        };
        let mut names: Vec<String> = children
            .into_iter()
            .filter_map(|o| match o {
                Object::Branch { name, .. } if name.starts_with(name_prefix) => {
                    Some(format!("{}{}", prefix, name))
                }
                _ => None,
            })
            .collect();
        names.sort();
        names
    }

    fn resolve_relative(current: &Path, input: &str) -> PathBuf {
        if input.starts_with('/') {
            return Self::normalize(Path::new(input));
        }
        let mut combined = current.to_path_buf();
        combined.push(input);
        Self::normalize(&combined)
    }

    fn normalize(path: &Path) -> PathBuf {
        let mut result = PathBuf::from("/");
        for component in path.components() {
            match component {
                Component::ParentDir => {
                    result.pop();
                }
                Component::Normal(c) => result.push(c),
                Component::RootDir | Component::CurDir => {}
                Component::Prefix(_) => {}
            }
        }
        result
    }
    /// Resolves `user_path` against an already-captured canonical local root. Used by the
    /// `put`/`get` planners, which pass the root captured together with the `LOCAL` binding they
    /// return, so path resolution and the vault binding always come from the same registration.
    fn resolve_local_path_in(root_canonical: &Path, user_path: &str) -> Result<PathBuf> {
        let absolute =
            std::path::absolute(user_path).map_err(|e| anyhow!("INVALID PATH: {}", e))?;
        let canonical = absolute
            .canonicalize()
            .map_err(|e| anyhow!("PATH DOESN'T EXIST OR IT IS INACCESSIBLE: {}", e))?;
        if let Some(path) = Self::path_in_local_root(root_canonical, &canonical) {
            return Ok(path);
        }
        Err(anyhow!(
            "path '{}' is outside the local vault (root: {})",
            user_path,
            root_canonical.display()
        ))
    }

    /// Maps a path on this computer to a directory inside the `LOCAL` working vault, for a
    /// frontend that was handed a filesystem path — such as a desktop file manager launched
    /// with a folder argument, or a directory dropped on its window. The returned path is
    /// vault-absolute: `/home/me/docs` inside a `$HOME` vault is `/docs`.
    ///
    /// Fails, without touching the session, when the local vault is disabled, the path
    /// doesn't exist or can't be read, isn't a directory, or resolves (after following
    /// symlinks, as the filesystem origin does) outside the local vault root. The error text
    /// is written for the user, because the GUI shows it as the detail of a `Failure`.
    pub fn local_vault_directory(&self, path: &Path) -> Result<PathBuf> {
        self.handle().local_vault_directory(path)
    }

    /// Canonicalizes a path on this computer, resolving relative paths against the current
    /// directory and following symlinks.
    fn canonical_local_path(path: &Path) -> std::io::Result<PathBuf> {
        std::path::absolute(path)?.canonicalize()
    }

    /// `canonical` as an absolute path inside the local vault rooted at `root_canonical`, or
    /// `None` when it lies outside that root. Shared by `put`/`get` and
    /// [`Self::local_vault_directory`] so both check containment the same way.
    fn path_in_local_root(root_canonical: &Path, canonical: &Path) -> Option<PathBuf> {
        canonical
            .strip_prefix(root_canonical)
            .ok()
            .map(|relative| PathBuf::from("/").join(relative))
    }

    pub async fn ls(&self) -> Result<()> {
        if self.current_vault.is_none() {
            return self.vaults();
        }
        for o in self.list_cwd().await? {
            println!("{}", o.get_name());
        }
        Ok(())
    }
    pub fn vaults(&self) -> Result<()> {
        for k in self.vault_names() {
            println!("{}", k);
        }
        Ok(())
    }
    /// Returns the sorted names of all configured vaults.
    pub fn vault_names(&self) -> Vec<String> {
        self.handle().vault_names()
    }

    /// The name of the local working vault, the fixed local side of [`Self::push_with`] and
    /// [`Self::pull_with`]. A frontend uses it to tell which vaults can be the other side.
    pub fn local_vault_name() -> &'static str {
        LOCAL_VAULT_NAME
    }
    /// Lists the objects in the current vault's current working directory.
    pub async fn list_cwd(&self) -> Result<Vec<Object>> {
        let Some(current_vault) = &self.current_vault else {
            return Err(anyhow!("NO VAULT SELECTED"));
        };
        let Some(vault) = self.shared.vault(current_vault) else {
            return Err(anyhow!("COULDN'T GET CURRENT WORKING VAULT"));
        };
        Ok(vault.list(&self.cwd).await?)
    }
    /// Captures the current registration of vault `name` for a later operation through an
    /// [`AppHandle`]. The binding is refused later if the vault is forgotten or replaced.
    pub fn bind(&self, name: &str) -> Result<VaultRef> {
        self.shared.bind(name)
    }

    /// Lists the children of the directory at `dir` (absolute) in vault `vault`, which needn't
    /// be the current one. A frontend checks a drop target with this before an upload, so it
    /// can ask about a name that's already taken instead of only learning from the error.
    pub async fn list_at(&self, vault: &str, dir: &Path) -> Result<Vec<Object>> {
        let vault = self.bind(vault)?;
        self.handle().list_at(&vault, dir).await
    }
    /// Fetches the full payload of `id` (a child of `list_cwd`) from the current vault.
    pub async fn fetch_object_bytes(&self, id: ObjectId) -> Result<Vec<u8>> {
        let Some(current_vault) = &self.current_vault else {
            return Err(anyhow!("NO VAULT SELECTED"));
        };
        let Some(vault) = self.shared.vault(current_vault) else {
            return Err(anyhow!("COULDN'T GET CURRENT WORKING VAULT"));
        };
        let mut stream = vault.fetch(id).await?;
        let mut bytes = Vec::new();
        while let Some(chunk) = stream.next().await {
            bytes.extend_from_slice(&chunk?);
        }
        Ok(bytes)
    }
    /// Reads a file addressed by its absolute vault path, wherever the session is now.
    /// Returns `None` for directories and files larger than `limit`. The stream is
    /// checked even when metadata reports a smaller size, since the file can grow
    /// between the listing and the read, and some origins omit the size entirely.
    pub async fn read_file_at_most(
        &self,
        vault: &str,
        path: &Path,
        limit: usize,
    ) -> Result<Option<Vec<u8>>> {
        let vault = self.bind(vault)?;
        self.handle().read_file_at_most(&vault, path, limit).await
    }

    /// Writes `bytes` back as the contents of `id` in the current vault — the return trip for
    /// [`Self::fetch_object_bytes`], so an object edited outside the app can be saved back to
    /// wherever its origin actually keeps it.
    pub async fn write_object_bytes(&self, id: ObjectId, bytes: Vec<u8>) -> Result<Object> {
        let vault = self.current_vault_name()?;
        self.write_object_bytes_in(vault, id, bytes).await
    }
    /// [`Self::write_object_bytes`] into vault `vault`, which needn't be the current one: a
    /// file opened from one vault may be saved after the user has moved on to another.
    pub async fn write_object_bytes_in(
        &self,
        vault: &str,
        id: ObjectId,
        bytes: Vec<u8>,
    ) -> Result<Object> {
        let vault = self.bind(vault)?;
        self.handle().write_object_bytes_in(&vault, id, bytes).await
    }
    /// `id` in the current vault, read from its origin rather than the cache. Take one before
    /// handing an object to an editor, so [`Self::save_edit`] can tell whether it changed
    /// underneath the edit.
    pub async fn fresh_object(&self, id: ObjectId) -> Result<Object> {
        let vault = self.current_vault_name()?;
        self.fresh_object_in(vault, id).await
    }
    /// [`Self::fresh_object`] in vault `vault`, which needn't be the current one.
    pub async fn fresh_object_in(&self, vault: &str, id: ObjectId) -> Result<Object> {
        let vault = self.bind(vault)?;
        self.handle().fresh_object_in(&vault, id).await
    }

    /// Saves an edited copy of `opened` (the object as it was when the edit began, from
    /// [`Self::fresh_object`]) back to the current vault, unless the object has changed since.
    /// Writing anyway would silently throw away whatever was saved in the meantime, from
    /// another device, a sync, or another editor.
    pub async fn save_edit(&self, opened: &Object, bytes: Vec<u8>) -> Result<SaveOutcome> {
        let vault = self.current_vault_name()?;
        self.save_edit_in(vault, opened, bytes).await
    }
    /// [`Self::save_edit`] into vault `vault`, which needn't be the current one. A frontend
    /// that keeps an opened file around while the user browses elsewhere has to remember which
    /// vault it came from: saving it into whichever vault is current by then would write to
    /// the wrong place, or to an object of the same id that happens to exist there.
    pub async fn save_edit_in(
        &self,
        vault: &str,
        opened: &Object,
        bytes: Vec<u8>,
    ) -> Result<SaveOutcome> {
        let vault = self.bind(vault)?;
        self.handle().save_edit_in(&vault, opened, bytes).await
    }

    /// The name of the current vault, or an error when none is selected.
    fn current_vault_name(&self) -> Result<&str> {
        self.current_vault
            .as_deref()
            .ok_or_else(|| anyhow!("NO VAULT SELECTED"))
    }

    pub fn select(&mut self, vault_name: String) -> Result<()> {
        if !self.shared.contains_vault(&vault_name) {
            return Err(anyhow!("VAULT '{}' DOESN'T EXIST", vault_name));
        }
        let Some(vault) = self.shared.vault(&vault_name) else {
            return Err(anyhow!("NO VAULT NAMED {}", vault_name));
        };
        self.current_vault = Some(vault_name);
        self.cwd = vault.get_id();
        self.cwd_path = PathBuf::from("/");
        Ok(())
    }

    /// Registers the vault described by the config file at `cfg`. The path is stored
    /// canonical (absolute, symlinks resolved), so the vault opens again from any directory.
    ///
    /// Re-registering the *same* config path is allowed and reloads it, which is how an edit to
    /// a config file is picked up. A different config claiming a name that's already taken is
    /// refused: silently replacing the entry would leave the original vault unreachable, with
    /// nothing pointing at its data any more. [`Self::forget_vault`] is the way to free a name.
    pub fn new_vault(&mut self, cfg: PathBuf) -> Result<()> {
        self.register_config(cfg, true).map(|_| ())
    }

    /// Whether a registry entry `existing` names the same file as the canonical path `cfg`.
    /// Entries saved before registration canonicalized paths can be relative or otherwise
    /// spelled differently; one that still resolves (from the current directory) to `cfg` is
    /// the same vault, so `new` updates it instead of refusing the name.
    fn is_same_config(existing: &Path, cfg: &Path) -> bool {
        existing
            .canonicalize()
            .is_ok_and(|existing| existing == cfg)
    }

    /// Drops `name` from the registry, so nimbus stops tracking it. Purely a bookkeeping
    /// operation: the vault's config file and everything in its origin are left untouched, and
    /// `new` with the same config re-registers it.
    ///
    /// `LOCAL` can't be forgotten — [`Self::init`] recreates it from `cli_config` on the next
    /// run, so it would silently come back; turn off `default_local_vault` instead.
    pub fn forget_vault(&mut self, name: String) -> Result<()> {
        if name == LOCAL_VAULT_NAME {
            return Err(anyhow!(
                "'{LOCAL_VAULT_NAME}' IS MANAGED BY cli_config — SET default_local_vault = false TO DROP IT"
            ));
        }
        // Against the registry, not the opened vaults: a vault whose config currently fails to
        // build is still registered, and forgetting it is exactly how you'd get rid of it.
        if !self.shared.contains_vault(&name) && !self.vault_configs.contains_key(&name) {
            return Err(anyhow!("VAULT '{}' DOESN'T EXIST", name));
        }
        self.remove_registration(&name)
    }

    pub async fn put(
        &mut self,
        path: String,
        vault: Option<String>,
        dest: Option<String>,
    ) -> Result<()> {
        self.put_with(path, vault, dest, false).await
    }

    /// [`Self::put`], optionally `force`-overwriting an existing object of the same name.
    pub async fn put_with(
        &mut self,
        path: String,
        vault: Option<String>,
        dest: Option<String>,
        force: bool,
    ) -> Result<()> {
        let operation = self.plan_put(path, vault, dest, force)?;
        self.handle()
            .execute_job_operation(&operation, None)
            .await
            .map(|_| ())
    }
    pub async fn get(
        &mut self,
        path: String,
        vault: Option<String>,
        dest: Option<String>,
    ) -> Result<()> {
        self.get_with(path, vault, dest, false).await
    }

    /// [`Self::get`], optionally `force`-overwriting an existing local object of the same name.
    pub async fn get_with(
        &mut self,
        path: String,
        vault: Option<String>,
        dest: Option<String>,
        force: bool,
    ) -> Result<()> {
        let operation = self.plan_get(path, vault, dest, force)?;
        self.handle()
            .execute_job_operation(&operation, None)
            .await
            .map(|_| ())
    }
    /// Uploads the file or directory at `local` into the existing directory `dest_dir`
    /// (absolute) of vault `vault`, named `name` (`None` keeps its own name). Directories are
    /// copied recursively. An existing object of that name is refused unless `force`, and a
    /// file never replaces a directory or the other way round (see [`Self::check_placement`]).
    /// A copy that fails partway removes what it wrote, unless something was there before.
    ///
    /// `local` is an absolute path anywhere on this machine, and needs no `LOCAL` vault. That is
    /// on purpose, unlike [`Self::put`], which only reads inside `LOCAL`'s root: there the path
    /// is typed, and the boundary stops a typo or a `../..` from reaching files the user never
    /// meant to hand to nimbus. Here the user picked the path in a frontend's file picker or
    /// dragged it from their file manager, so it is exactly the file they chose, and it can be
    /// on another drive or a mounted device that no configured root covers.
    ///
    /// A symlink chosen as `local` is followed (it is uploaded under the link's own name).
    /// Symlinks inside an uploaded directory are followed only while they stay inside it; one
    /// that leads out of the directory (to a sibling, a parent, or anywhere else) is never
    /// read, and fails the copy, which then removes what it wrote (see [`Self::local_source`]).
    pub async fn upload(
        &self,
        local: &Path,
        vault: &str,
        dest_dir: &Path,
        name: Option<&str>,
        force: bool,
        progress: Option<&Progress>,
    ) -> Result<Object> {
        let vault = self.bind(vault)?;
        self.handle()
            .upload(local, &vault, dest_dir, name, force, progress)
            .await
    }

    /// Downloads the object at `source` (absolute, in vault `vault`) into the existing local
    /// directory `dest_dir`, named `name` (`None` keeps its own name). The same recursion,
    /// collision and clean-up rules as [`Self::upload`] apply, and for the same reason as there,
    /// `dest_dir` can be anywhere on this machine rather than only inside `LOCAL`'s root
    /// (compare [`Self::get`]).
    pub async fn download(
        &self,
        vault: &str,
        source: &Path,
        dest_dir: &Path,
        name: Option<&str>,
        force: bool,
        progress: Option<&Progress>,
    ) -> Result<()> {
        let vault = self.bind(vault)?;
        self.handle()
            .download(&vault, source, dest_dir, name, force, progress)
            .await
    }

    /// The shared body of [`Self::upload`] and [`Self::download`]: checks that `source_id` may
    /// land as `name` under `dest_parent_id`, then copies it there recursively, cleaning up
    /// after a copy that fails. `shown` is the destination path used in error messages.
    #[allow(clippy::too_many_arguments)]
    async fn place(
        source: &Vault,
        source_id: ObjectId,
        dest: &Vault,
        dest_parent_id: &ObjectId,
        name: &str,
        shown: &Path,
        force: bool,
        progress: Option<&Progress>,
    ) -> Result<Object> {
        // A transient filesystem vault uses its chosen folder as the root. Get its real branch
        // metadata so the snapshot can place it as a named child of the destination.
        source.get_fresh(source_id.clone()).await?;
        Self::copy_or_clean_up(
            (source, source_id),
            (dest, dest_parent_id, name),
            Placement::Verify {
                replace_file: force,
                shown,
                ignore_source: false,
            },
            progress,
        )
        .await
        .map(|copied| copied.object)
    }

    /// A throwaway fs vault holding `local`, the id of `local` in it, and the name `local` was
    /// picked under: the source side of [`Self::upload`], so the copy goes through the same
    /// [`Self::deep_copy`] as every other transfer.
    ///
    /// A directory is the vault's root itself, resolved to its real path first. That root is
    /// what the fs origin's containment check measures links against, so a link inside the
    /// directory that leads out of it (`notes -> ../secret.txt`, `keys -> ~/.ssh`, `up -> ..`)
    /// is refused when the copy reads it, instead of uploading whatever sits beside the
    /// directory. A single file has no directory of its own, so its vault is rooted at the
    /// directory holding it; a file has nothing inside to follow, so that wider root exposes
    /// nothing. Either way a symlink chosen as `local` itself is resolved first, so the vault
    /// holds what it points at, and the name stays the link's, the one the user chose.
    fn local_source(local: &Path) -> Result<(Vault, ObjectId, String)> {
        let entry = std::fs::symlink_metadata(local)
            .map_err(|e| anyhow!("'{}' doesn't exist or can't be read: {e}", local.display()))?;
        let is_dir = entry.is_dir() || (entry.file_type().is_symlink() && local.is_dir());
        let real = match entry.file_type().is_symlink() || is_dir {
            true => local.canonicalize().map_err(|e| {
                anyhow!(
                    "'{}' can't be resolved to a real path: {e}",
                    local.display()
                )
            })?,
            false => std::path::absolute(local)
                .map_err(|e| anyhow!("invalid path '{}': {e}", local.display()))?,
        };
        let Some(name) = Self::utf8_file_name(local) else {
            return Err(Self::not_uploadable(local));
        };
        if is_dir {
            let vault = Self::transient_fs_vault(real)?;
            let root = vault.get_id();
            return Ok((vault, root, name.to_string()));
        }
        // `C:\x.txt` has the parent `C:\` and `/x.txt` has `/`; only a filesystem root (or a
        // link to one) has none, and that is a directory, handled above.
        let (Some(parent), Some(real_name)) = (real.parent(), Self::utf8_file_name(&real)) else {
            return Err(Self::not_uploadable(local));
        };
        let vault = Self::transient_fs_vault(parent.to_path_buf())?;
        // An fs origin's ids are paths relative to its root, so this is `local`'s id without
        // having to `find` it by listing the whole directory around it.
        Ok((vault, ObjectId::from(real_name), name.to_string()))
    }

    /// Why [`Self::local_source`] can't take `local`: it has no name to land under in a vault.
    fn not_uploadable(local: &Path) -> anyhow::Error {
        anyhow!(
            "'{}' can't be uploaded: it is a filesystem root or its name isn't valid UTF-8",
            local.display()
        )
    }

    /// `path`'s last component, if it has one that is valid UTF-8 (object names are strings).
    fn utf8_file_name(path: &Path) -> Option<&str> {
        path.file_name().and_then(|name| name.to_str())
    }

    /// An fs vault over `root` that lives only as long as one upload or download, built the
    /// same way [`Self::init`] builds `LOCAL`. It is never registered, so it doesn't show up in
    /// [`Self::vault_names`] or the session file.
    fn transient_fs_vault(root: PathBuf) -> Result<Vault> {
        let origin = OriginConfig::Fs { root }.build()?;
        Ok(Vault::from_parts(
            String::from("transfer"),
            Arc::from(origin),
            ObjectId::from("/"),
        )?)
    }

    /// The name a transferred object lands under: `name` when given (checked to be a single
    /// path component, so it can't place the object somewhere else), else the source's own.
    fn target_name(name: Option<&str>, source_name: &str) -> Result<String> {
        match name {
            Some(name) => {
                nimbus_vault::object::validate_name(name)?;
                Ok(name.to_string())
            }
            None => Ok(source_name.to_string()),
        }
    }

    /// Splits a `vault:path` spec into the vault it names and the path within it. The `vault:`
    /// prefix is what distinguishes a vault from a same-named sibling directory, so `docs` is
    /// always a relative path while `docs:` always addresses the vault called `docs`. A spec
    /// with no recognised `vault:` prefix is left whole as a path (so a stray colon in an
    /// object's name doesn't get mistaken for a vault prefix).
    fn split_vault_spec(&self, spec: &str) -> (Option<String>, String) {
        match spec.split_once(':') {
            Some((prefix, rest)) if self.shared.contains_vault(prefix) => {
                (Some(prefix.to_string()), rest.to_string())
            }
            _ => (None, spec.to_string()),
        }
    }

    /// Resolves a `vault:path` spec to the vault it lives in and its absolute path there.
    /// A vault-qualified spec resolves from *that* vault's root (there is no cwd in a vault
    /// you aren't standing in); an unqualified one resolves relative to `cwd_path` inside
    /// `fallback_vault`, or the current vault when that's `None`. The vault is bound to its
    /// current registration here so a later plan/queue cannot retarget a replaced vault.
    fn resolve_spec(
        &self,
        spec: &str,
        fallback_vault: Option<&str>,
    ) -> Result<(VaultRef, PathBuf)> {
        match self.split_vault_spec(spec) {
            (Some(vault), path) => Ok((
                self.bind(&vault)?,
                Self::resolve_relative(Path::new("/"), &path),
            )),
            (None, path) => {
                let vault = fallback_vault
                    .map(String::from)
                    .or_else(|| self.current_vault.clone())
                    .ok_or_else(|| anyhow!("NO VAULT SPECIFIED AND NO CURRENT VAULT SELECTED"))?;
                Ok((
                    self.bind(&vault)?,
                    Self::resolve_relative(&self.cwd_path, &path),
                ))
            }
        }
    }

    /// Copies the object at `name` to `destination`. Both are `vault:path` specs (see
    /// `resolve_spec`): unqualified they resolve inside `vault` — or the current vault
    /// when that's omitted — relative to `cwd_path`, while a `vault:` prefix addresses another
    /// vault from its root, which is how a copy crosses vaults.
    ///
    /// The destination may be either an existing directory (the object lands inside it, keeping
    /// its name) or a path that doesn't exist yet (the object lands in its parent under that new
    /// name) — so `cp notes.txt backup:/inbox` and `cp notes.txt backup:/inbox/copy.txt` both
    /// work. See `resolve_destination`.
    ///
    /// The two sides may be backed by different origin types (e.g. an `fs` vault and one backed
    /// by another vault via `OriginVault`), since every step below (`find`/`get`/`put`/`fetch`/
    /// `send`) goes through the `Vault`/`Origin` trait rather than anything origin-specific. A
    /// directory is copied recursively via `deep_copy`, which writes each descendant
    /// straight to the destination's origin as it goes — there is no separate "sync" step, since
    /// `Vault::put` and `send` already write through to `Origin::put`/`send`. Each child file
    /// of a copied folder is read fresh with `get` immediately before it is placed (one extra
    /// `get` per file), so bytes edited after the folder was listed are stamped with their
    /// fresh metadata.
    pub async fn cp(
        &mut self,
        name: String,
        destination: String,
        vault: Option<String>,
    ) -> Result<()> {
        self.transfer(name, destination, vault, false, false).await
    }

    /// [`Self::cp`], optionally `force`-overwriting an existing object of the same name.
    pub async fn cp_with(
        &mut self,
        name: String,
        destination: String,
        vault: Option<String>,
        force: bool,
    ) -> Result<()> {
        self.transfer(name, destination, vault, false, force).await
    }

    /// Same as [`Self::cp`], but removes the copied source once the copy has completed. Each
    /// child leaf is read fresh with `get` and stored back in the snapshot before it is placed,
    /// so an edit made after its folder was listed but before its turn is copied with its fresh
    /// metadata and its source is removed. Only items added after the listing, or changed after
    /// their own refresh, are kept and reported as a partial completion. The per-file refresh
    /// costs one extra `get` per child file during the copy, and removing the source is another
    /// walk: on a remote origin it costs one `get` per file and one `list` per folder.
    pub async fn mv(
        &mut self,
        name: String,
        destination: String,
        vault: Option<String>,
    ) -> Result<()> {
        self.transfer(name, destination, vault, true, false).await
    }

    /// [`Self::mv`], optionally `force`-overwriting an existing object of the same name.
    pub async fn mv_with(
        &mut self,
        name: String,
        destination: String,
        vault: Option<String>,
        force: bool,
    ) -> Result<()> {
        self.transfer(name, destination, vault, true, force).await
    }

    /// Shared body of [`Self::cp`] and [`Self::mv`]; `delete_source` is the only difference.
    async fn transfer(
        &mut self,
        name: String,
        destination: String,
        vault: Option<String>,
        delete_source: bool,
        force: bool,
    ) -> Result<()> {
        let operation = self.plan_transfer(name, destination, vault, delete_source, force)?;
        self.handle()
            .execute_job_operation(&operation, None)
            .await
            .map(|_| ())
    }

    /// Transfers a checked placement. Moving within the same vault uses its native rename when
    /// available, so large trees take one operation. The fallback copies from a snapshot first
    /// and then removes only what that snapshot copied, leaving the source intact if the copy
    /// fails and keeping (and reporting) anything that changed in the source meanwhile.
    async fn transfer_placed(
        (source, source_id): (&Vault, ObjectId),
        (dest, parent, name): (&Vault, &ObjectId, &str),
        mode: TransferMode,
        placement: Placement<'_>,
        progress: Option<&Progress>,
    ) -> Result<()> {
        if let Some(progress) = progress {
            progress.check_cancelled()?;
        }
        if mode == TransferMode::Move && std::ptr::eq(source, dest) {
            // A native move may replace an existing destination on some origins, so only
            // ask for the replacing primitive when this placement allows replacement. When
            // replacement isn't allowed, try the atomic no-replace move; origins that don't
            // support it keep the documented live-check-then-rename fallback instead of
            // failing the move, and the copy fallback also rechecks.
            let replace = match placement {
                Placement::Resolved { existed } => existed,
                Placement::Verify { replace_file, .. } => replace_file,
            };
            let renamed = if replace {
                source.rename(&source_id, parent, name).await
            } else {
                match source.rename_no_replace(&source_id, parent, name).await {
                    Err(VaultError::Unsupported(_)) => {
                        source.rename(&source_id, parent, name).await
                    }
                    result => result,
                }
            };
            match renamed {
                Ok(_) => return Ok(()),
                Err(VaultError::Unsupported(_)) => {}
                Err(e) => return Err(e.into()),
            }
        }

        let copied = Self::copy_or_clean_up(
            (source, source_id.clone()),
            (dest, parent, name),
            placement,
            progress,
        )
        .await?;
        if mode == TransferMode::Move {
            // A cancel that arrived while the final send/commit ran is still a cancel: keep
            // the source and remove a destination that didn't exist before.
            if let Some(progress) = progress
                && let Err(error) = progress.check_cancelled()
            {
                if !copied.existed {
                    let _ = dest.delete(&copied.object.get_id()).await;
                }
                return Err(error);
            }
            // Cancellation is not checked during the removal walk: a cancel after the copy
            // succeeded must not leave the source half-removed. The token was checked just
            // above, before any removal began.
            match remove_copied(source, &copied.snapshot).await {
                Ok(leftovers) if leftovers.is_empty() => {}
                Ok(leftovers) => return Err(leftovers.into_move_error()),
                Err(error) => return Err(move_removal_failed(error)),
            }
        }
        Ok(())
    }

    /// Checks whether `source` may be written as `name` under `parent` in `dest`, and returns
    /// whether something was already there. An existing object is only replaced with `force`,
    /// and a file never replaces a directory or the other way round, even with `force`.
    /// `shown` is the path used in error messages.
    async fn check_placement(
        dest: &Vault,
        parent: &ObjectId,
        name: &str,
        source: &Object,
        force: bool,
        shown: &Path,
    ) -> Result<bool> {
        let children = dest.list(parent.clone()).await?;
        let Some(existing) = children.iter().find(|child| child.get_name() == name) else {
            return Ok(false);
        };
        let is_dir = |o: &Object| !matches!(o, Object::Leaf { .. });
        if is_dir(existing) != is_dir(source) {
            return Err(anyhow!(
                "'{}' already exists and is a {}",
                shown.display(),
                if is_dir(existing) {
                    "directory"
                } else {
                    "file"
                }
            ));
        }
        if !force {
            return Err(anyhow!(
                "'{}' already exists — use --force to overwrite it",
                shown.display()
            ));
        }
        Ok(true)
    }

    /// Copies `source_id`'s subtree from `source` into `dest_parent_id` within `dest` as `name`
    /// ([`Self::deep_copy`] from a [`Snapshot`] taken first), and doesn't leave a half-copied
    /// object behind: if the copy fails partway and nothing was at the destination before
    /// (`existed` is false), whatever was written there is deleted again before the error is
    /// returned. Returns the top-level object put in `dest` together with the snapshot, which a
    /// move uses to remove only the copied source items.
    ///
    /// The whole source tree is listed before anything is written. Copying while listing would
    /// walk into the copy itself whenever the destination lies inside the source: the
    /// into-itself guard in [`Self::transfer`] catches that within one vault, but not between
    /// two vaults over the same files (an upload from a folder into a vault rooted around it),
    /// where nothing short of a snapshot can tell the copy from the original. With `progress`,
    /// the snapshot's totals are reported once before the first file.
    ///
    /// Immediately before each child leaf is placed, [`App::deep_copy`] reads it fresh with
    /// `get` and combines that with the listing ([`nimbus_vault::object::Object::refreshed`]),
    /// storing the refreshed object back in the snapshot for a move's removal walk. A folder
    /// copy therefore costs one extra `get` per child file on the source; the top-level object
    /// is already read fresh here and branches are not refreshed. A listed file that has become
    /// a folder fails the copy naming its path before anything is placed for it.
    async fn copy_or_clean_up(
        (source, source_id): (&Vault, ObjectId),
        (dest, parent, name): (&Vault, &ObjectId, &str),
        placement: Placement<'_>,
        progress: Option<&Progress>,
    ) -> Result<Copied> {
        let top = source.get_fresh(source_id.clone()).await?;
        let mut snapshot = Snapshot::take(source, top, progress).await?;
        if let Some(progress) = progress {
            progress.check_cancelled()?;
            let (files, bytes) = snapshot.totals();
            progress.report(TransferEvent::Total { files, bytes });
        }
        let (name, existed) = match placement {
            Placement::Resolved { existed } => (name.to_owned(), existed),
            Placement::Verify {
                replace_file,
                shown,
                ignore_source,
            } => {
                let ignore = ignore_source.then_some(&source_id);
                Self::check_exact_placement(
                    dest,
                    parent,
                    name,
                    &snapshot.object,
                    replace_file,
                    shown,
                    ignore,
                )
                .await?
            }
        };
        // A rejected put can mean another writer created something at this name. Only clean up
        // after a successful put so an error at the very first write can't delete that object.
        let placed = Self::place_snapshot(dest, &snapshot, parent, Some(&name)).await?;
        if let Err(error) = Self::deep_copy(
            source,
            dest,
            &mut snapshot,
            &placed,
            progress,
            Path::new(""),
        )
        .await
        {
            if !existed {
                let _ = dest.delete(&placed.get_id()).await;
            }
            return Err(error);
        }
        // `deep_copy` returns once the destination has accepted the final chunk; a cancel can
        // arrive while that send/commit is still finishing. Check once more before reporting
        // success (and before a move would delete its source), undoing a new destination.
        if let Some(progress) = progress
            && let Err(error) = progress.check_cancelled()
        {
            if !existed {
                let _ = dest.delete(&placed.get_id()).await;
            }
            return Err(error);
        }
        Ok(Copied {
            object: placed,
            existed,
            snapshot,
        })
    }

    /// Works out what a `cp`/`mv` destination path means: an existing directory to copy *into*,
    /// or a not-yet-existing path to copy *as*.
    ///
    /// An existing *file* is only a target with `force`, the same rule as copying into a
    /// directory that already holds that name (see [`Self::check_placement`]), so a mistyped
    /// destination can't silently replace whatever was there.
    async fn resolve_destination(
        dest: &Vault,
        dest_path: &Path,
        force: bool,
    ) -> Result<Destination> {
        if let Ok(id) = dest.find(dest_path.to_path_buf()).await {
            match dest.get_fresh(id.clone()).await? {
                Object::Branch { .. } | Object::Root { .. } => return Ok(Destination::Into(id)),
                _ if !force => {
                    return Err(anyhow!(
                        "'{}' already exists — use --force to overwrite it",
                        dest_path.display()
                    ));
                }
                _ => {}
            }
        }

        let parent = dest_path
            .parent()
            .ok_or_else(|| anyhow!("INVALID DESTINATION '{}'", dest_path.display()))?;
        let new_name = dest_path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| anyhow!("INVALID DESTINATION '{}'", dest_path.display()))?
            .to_string();

        let parent_id = dest
            .find(parent.to_path_buf())
            .await
            .map_err(|_| anyhow!("'{}' doesn't exist", parent.display()))?;
        match dest.get(parent_id.clone()).await? {
            Object::Branch { .. } | Object::Root { .. } => Ok(Destination::As(parent_id, new_name)),
            _ => Err(anyhow!("'{}' is not a directory", parent.display())),
        }
    }

    /// Creates a directory at `path` (a `vault:path` spec, see `resolve_spec`),
    /// failing rather than clobbering anything already there.
    pub async fn mkdir(&mut self, path: String, vault: Option<String>) -> Result<()> {
        let operation = self.plan_mkdir(path, vault)?;
        self.handle()
            .execute_job_operation(&operation, None)
            .await
            .map(|_| ())
    }

    /// Creates an empty file at `path` (a `vault:path` spec), failing rather than clobbering
    /// anything already there — which is why this isn't `touch`'s usual "create or update the
    /// timestamp": an origin's `put` truncates, so silently succeeding on an existing path
    /// would empty it.
    pub async fn touch(&mut self, path: String, vault: Option<String>) -> Result<()> {
        let operation = self.plan_touch(path, vault)?;
        self.handle()
            .execute_job_operation(&operation, None)
            .await
            .map(|_| ())
    }

    /// Renames the object at `path` (a `vault:path` spec) to `new_name`, in place.
    ///
    /// `Origin` has no rename primitive — `put` always writes an object under its own
    /// `get_name()` — so this is a copy under the new name followed by removing the copied
    /// original from its snapshot. Each child leaf of a copied folder is read fresh with `get`
    /// before it is placed (one extra `get` per file), so an edit made after the folder was
    /// listed is stamped with its fresh metadata; only items added after the listing, or changed
    /// after their own refresh, are kept and reported as a partial completion. That's correct for
    /// every origin but costs a full data copy, which is worth knowing for large objects on a
    /// remote origin; the removal walk also costs one `get` per file and one `list` per folder on
    /// that origin.
    pub async fn rename(
        &mut self,
        path: String,
        new_name: String,
        vault: Option<String>,
    ) -> Result<()> {
        let operation = self.plan_rename(path, new_name, vault)?;
        self.handle()
            .execute_job_operation(&operation, None)
            .await
            .map(|_| ())
    }

    /// Creates the destination entry for a snapshot node. A copy keeps the source's modification
    /// time so the next push or pull can recognise it as the same version, but not the source's
    /// local `META_SYMLINK` marker: the destination entry is not that link.
    async fn place_snapshot(
        dest: &Vault,
        snapshot: &Snapshot,
        parent: &ObjectId,
        name: Option<&str>,
    ) -> Result<Object> {
        let mut object = snapshot.object.clone();
        if let Some(name) = name {
            object.with_name(name.to_owned());
        }
        object.clear_symlink_marker();
        let mut placed = dest.put(&mut object, parent).await?;
        if let Some(meta) = object.get_meta() {
            placed.set_meta(meta);
        }
        Ok(placed)
    }

    /// Copies the payload and descendants of `snapshot` to its already created destination.
    /// The children come from the snapshot, so an upload into the folder it reads never lists
    /// its own results. Each child leaf is refreshed from `source` and stored back in the
    /// snapshot immediately before it is placed, so bytes edited after the listing are stamped
    /// with their own metadata and a move later removes only files that still match what it
    /// copied. Progress names each individual file relative to the top-level parent.
    async fn deep_copy(
        source: &Vault,
        dest: &Vault,
        snapshot: &mut Snapshot,
        placed: &Object,
        progress: Option<&Progress>,
        parent_path: &Path,
    ) -> Result<()> {
        if let Some(progress) = progress {
            progress.check_cancelled()?;
        }
        let path = parent_path.join(placed.get_name());
        match placed {
            Object::Leaf { .. } => {
                if let Some(progress) = progress {
                    progress.report(TransferEvent::File {
                        path,
                        size: snapshot.object.get_meta().and_then(|m| m.size),
                    });
                    progress.check_cancelled()?;
                }
                let mut bytes = source
                    .fetch(snapshot.object.get_id())
                    .await
                    .map_err(|e| crate::progress::cancelled_or(progress, e))?;
                if let Some(progress) = progress {
                    bytes = progress.count(bytes);
                    progress.check_cancelled()?;
                }
                dest.send(placed, bytes)
                    .await
                    .map_err(|e| crate::progress::cancelled_or(progress, e))?;
            }
            Object::Branch { .. } => {
                let parent = placed.get_id();
                for child in &mut snapshot.children {
                    if let Some(progress) = progress {
                        progress.check_cancelled()?;
                    }
                    let child_path = path.join(child.object.get_name());
                    child.refresh_leaf(source, &child_path, progress).await?;
                    let entry = Self::place_snapshot(dest, child, &parent, None).await?;
                    Box::pin(Self::deep_copy(
                        source, dest, child, &entry, progress, &path,
                    ))
                    .await?;
                }
            }
            Object::Root { .. } => {}
        }
        Ok(())
    }
    /// Deletes the object at `path` (a `vault:path` spec, see `resolve_spec`).
    ///
    /// Without `force`, a directory with anything in it is refused, so a mistyped path can't
    /// take a subtree down with it. That check only applies to directories: asking an origin to
    /// list a leaf is an error rather than an empty listing, so running it unconditionally would
    /// make every file undeletable without `force`.
    pub async fn delete(&mut self, path: String, vault: Option<String>, force: bool) -> Result<()> {
        let operation = self.plan_delete(path, vault, force)?;
        self.handle()
            .execute_job_operation(&operation, None)
            .await
            .map(|_| ())
    }

    pub async fn push(&mut self, vault: Option<String>) -> Result<SyncReport> {
        self.push_with(vault, false).await
    }
    /// [`Self::push`], optionally `force`-overwriting remote files that are newer than the
    /// local ones (reported as conflicts otherwise).
    pub async fn push_with(&mut self, vault: Option<String>, force: bool) -> Result<SyncReport> {
        let operation = self.plan_push(vault, force)?;
        Ok(self
            .handle()
            .execute_job_operation(&operation, None)
            .await?
            .sync
            .expect("a push returns a sync report"))
    }

    pub async fn pull(&mut self, vault: Option<String>) -> Result<SyncReport> {
        self.pull_with(vault, false).await
    }
    /// [`Self::pull`], optionally `force`-overwriting local files that are newer than the
    /// remote ones (reported as conflicts otherwise).
    pub async fn pull_with(&mut self, vault: Option<String>, force: bool) -> Result<SyncReport> {
        let operation = self.plan_pull(vault, force)?;
        Ok(self
            .handle()
            .execute_job_operation(&operation, None)
            .await?
            .sync
            .expect("a pull returns a sync report"))
    }
    pub fn exit(&mut self) -> Result<()> {
        self.save()?;
        std::process::exit(0);
    }
}

#[cfg(test)]
#[path = "tests/app.rs"]
mod tests;
