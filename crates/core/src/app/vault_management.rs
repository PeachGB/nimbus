//! The creator and registry changes share App's session file with the CLI and TUI.

use super::{APP_ROOT_ID, App, LOCAL_VAULT_NAME};
use crate::vault_creation::{
    SavedVaultFiles, VaultDraft, VaultStorage, build_config, default_key_path, validate_name,
    write_new_key,
};
use anyhow::{Context as _, Result, anyhow, bail};
use nimbus_vault::{
    config::{OriginConfig, VaultConfig},
    crypt::CryptKey,
    fsutil,
    object::ObjectId,
    secret::Secret,
    vault::Vault,
};
use std::path::{Path, PathBuf};

/// What registering a vault config did: the vault's name and whether an existing registration
/// under that name was replaced (for example a config reloaded from the same path).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultRegistration {
    pub name: String,
    /// True when a vault was already registered or open under `name`. Every insertion issues a
    /// fresh registration id, so bindings from the earlier registration are now stale.
    pub replaced: bool,
}

/// The session position a registry change displaced, kept so a failed save can put it back.
struct DisplacedPosition {
    saved_session: Option<(String, PathBuf)>,
    focused: Option<(Option<String>, ObjectId, PathBuf)>,
}

impl App {
    /// Includes unavailable registrations so the user can still forget their configs.
    pub fn registered_vault_names(&self) -> Vec<String> {
        let mut names: Vec<_> = self.vault_configs.keys().cloned().collect();
        names.sort();
        names
    }

    /// Registers a config picked in a frontend and returns its name for navigation.
    pub fn register_vault(&mut self, cfg: PathBuf) -> Result<String> {
        self.register_vault_outcome(cfg).map(|outcome| outcome.name)
    }

    /// Registers a config picked in a frontend and reports whether its registration replaced an
    /// existing one, so a frontend can retire state bound to the old registration.
    pub fn register_vault_outcome(&mut self, cfg: PathBuf) -> Result<VaultRegistration> {
        self.register_config(cfg, false)
    }

    pub(super) fn register_config(
        &mut self,
        cfg: PathBuf,
        allow_local: bool,
    ) -> Result<VaultRegistration> {
        let cfg = cfg
            .canonicalize()
            .with_context(|| format!("Couldn't open the vault config at {}.", cfg.display()))?;
        let vault = Vault::new(cfg.clone())?;
        let name = vault.get_name().clone();

        if !allow_local && name.eq_ignore_ascii_case(LOCAL_VAULT_NAME) {
            bail!("The name LOCAL is reserved for this computer's filesystem.");
        }
        let disk = Self::read_state(&self.state_path).ok().flatten();
        let mut old_alias = None;
        for existing in self.vault_configs.get(&name).into_iter().chain(
            disk.as_ref()
                .and_then(|state| state.vault_configs.get(&name)),
        ) {
            if existing == &cfg {
                continue;
            }
            if !Self::is_same_config(existing, &cfg) {
                bail!(
                    "A vault named “{name}” is already registered from {}. Forget it or choose a different name.",
                    existing.display()
                );
            }
            old_alias = Some(existing.clone());
        }
        let replaced = self.shared.contains_vault(&name) || self.vault_configs.contains_key(&name);
        // Reloading a vault from the same config path issues a fresh registration id. Clear the
        // position tied to the old registration so a failed reload cannot leave the session
        // pointing into the replacement's root, and restore everything if the registry save
        // fails.
        let displaced = replaced.then(|| self.displace_position(&name));
        let old = self.vault_configs.insert(name.clone(), cfg.clone());
        self.registered.insert(name.clone());
        let saved = self.save();
        self.registered.remove(&name);
        if let Err(error) = saved {
            match old {
                Some(old) => self.vault_configs.insert(name, old),
                None => self.vault_configs.remove(&name),
            };
            if let Some(displaced) = displaced {
                self.restore_position(displaced);
            }
            return Err(error.context("Couldn't save the vault registry."));
        }
        if let Some(old_alias) = old_alias {
            self.warnings.push(format!(
                "NOTE: vault '{name}' was registered as {}; now stored as {}",
                old_alias.display(),
                cfg.display()
            ));
        }
        self.warnings.extend(Self::vault_warnings(&cfg, &vault));
        self.shared.insert_vault(name.clone(), vault);
        Ok(VaultRegistration { name, replaced })
    }

    /// Takes the session position tied to `name`: the focused vault/folder when it is the
    /// current one, and any remembered session entry for that name. A failed registry save can
    /// pass the result to [`Self::restore_position`].
    fn displace_position(&mut self, name: &str) -> DisplacedPosition {
        let saved_session = self.saved_session.take();
        let focused = (self.current_vault.as_deref() == Some(name)).then(|| {
            (
                self.current_vault.take(),
                std::mem::replace(&mut self.cwd, ObjectId::from(APP_ROOT_ID)),
                std::mem::replace(&mut self.cwd_path, PathBuf::from("/")),
            )
        });
        self.saved_session = saved_session.clone().filter(|(vault, _)| vault != name);
        DisplacedPosition {
            saved_session,
            focused,
        }
    }

    fn restore_position(&mut self, displaced: DisplacedPosition) {
        if let Some((vault, cwd, path)) = displaced.focused {
            self.current_vault = vault;
            self.cwd = cwd;
            self.cwd_path = path;
        }
        self.saved_session = displaced.saved_session;
    }

    pub(super) fn remove_registration(&mut self, name: &str) -> Result<()> {
        let displaced = self.displace_position(name);
        self.forgotten.insert(name.to_owned());
        let old_config = self.vault_configs.remove(name);
        let result = self.save();
        self.forgotten.remove(name);
        if let Err(error) = result {
            if let Some(old_config) = old_config {
                self.vault_configs.insert(name.to_owned(), old_config);
            }
            self.restore_position(displaced);
            return Err(error.context("Couldn't save the vault registry."));
        }
        self.shared.remove_vault(name);
        Ok(())
    }

    /// Creates the requested storage, key and config, then registers it. If saving or
    /// registration fails, keep the draft and `files` for retrying the remaining steps.
    pub fn create_vault(
        &mut self,
        draft: VaultDraft,
        files: &mut SavedVaultFiles,
    ) -> Result<String> {
        self.create_vault_outcome(draft, files)
            .map(|outcome| outcome.name)
    }

    /// [`Self::create_vault`], also reporting whether registering the new config replaced an
    /// existing registration of its name.
    pub fn create_vault_outcome(
        &mut self,
        draft: VaultDraft,
        files: &mut SavedVaultFiles,
    ) -> Result<VaultRegistration> {
        let config_dir = VaultConfig::default_dir();
        let managed = dirs::data_local_dir().map(|dir| dir.join("nimbus").join("vaults"));
        self.create_vault_at(
            draft,
            files,
            &config_dir,
            managed.as_deref(),
            default_key_path,
        )
    }

    fn create_vault_at(
        &mut self,
        draft: VaultDraft,
        files: &mut SavedVaultFiles,
        config_dir: &Path,
        managed: Option<&Path>,
        key_path: impl FnOnce(&str) -> PathBuf,
    ) -> Result<VaultRegistration> {
        let VaultDraft {
            name,
            root_id,
            storage,
            backup,
        } = draft;
        validate_name(&name)?;
        let config = config_dir.join(format!("{name}.toml"));
        if files.config.as_ref() == Some(&config) {
            return self.finish_created_vault(config, files);
        }
        // A written config must be finished before choosing another vault. Before a config
        // exists, only an attempt's managed folder or a kept key can remain; choosing a new
        // name leaves any kept key on disk but starts with clean bookkeeping.
        if files.config.is_some() && files.target.as_ref() != Some(&config) {
            bail!("Finish the previous vault creation or start with a fresh draft.");
        }
        // Validate the next draft before touching the previous attempt's bookkeeping, so a
        // failed name/backup/storage choice can still go back to the retained key and retry.
        self.check_creation_name(&name, &config)?;
        let key = backup
            .as_ref()
            .map(|backup| backup.confirmed_key())
            .transpose()?;
        let replacing_incomplete = files.config.is_none()
            && files
                .target
                .as_ref()
                .is_some_and(|target| target != &config);
        let previous = replacing_incomplete
            .then(|| (files.key.clone(), files.target.clone(), files.key_written));
        if replacing_incomplete {
            discard_incomplete_attempt(files)
                .context("Couldn't clean up the previous unfinished vault creation.")?;
        }
        files.target = Some(config.clone());
        let origin = match prepare_storage(storage, managed, &name, files) {
            Ok(origin) => origin,
            Err(error) => {
                restore_incomplete(files, previous.as_ref());
                return Err(error);
            }
        };
        if let Some(key) = key {
            let path = key_path(&name);
            let state = match inspect_key_file(&path, key) {
                Ok(state) => state,
                Err(error) => {
                    let cleanup = rollback_failed_key_write(files);
                    let error = anyhow::Error::from(error)
                        .context(format!("Couldn't check the key at {}.", path.display()));
                    restore_incomplete(files, previous.as_ref());
                    return Err(match cleanup {
                        Ok(()) => error,
                        Err(cleanup) => cleanup.context(format!("{error:#}")),
                    });
                }
            };
            match state {
                KeyFileState::Missing => {
                    if let Err(error) = write_new_key(&path, key) {
                        let cleanup = rollback_failed_key_write(files);
                        let error = anyhow::Error::from(error)
                            .context(format!("Couldn't save the key at {}.", path.display()));
                        restore_incomplete(files, previous.as_ref());
                        return Err(match cleanup {
                            Ok(()) => error,
                            Err(cleanup) => cleanup.context(format!("{error:#}")),
                        });
                    }
                    files.key = Some(path);
                    files.key_written = true;
                }
                KeyFileState::Matches => {
                    // Reuse an existing key file only when it is byte-for-byte the confirmed
                    // backup key. A key file this form did not write is never removed later.
                    let was_written_here = files.key.as_ref() == Some(&path) && files.key_written;
                    files.key = Some(path);
                    files.key_written = was_written_here;
                }
                KeyFileState::Different => {
                    let cleanup = rollback_failed_key_write(files);
                    let error = anyhow!(
                        "Couldn't save the key at {}. A different key file already exists there.",
                        path.display()
                    );
                    restore_incomplete(files, previous.as_ref());
                    return Err(match cleanup {
                        Ok(()) => error,
                        Err(cleanup) => cleanup.context(format!("{error:#}")),
                    });
                }
                KeyFileState::NotRegular => {
                    let cleanup = rollback_failed_key_write(files);
                    let error = anyhow!(
                        "Couldn't save the key at {}. The path is occupied by something that \
                         isn't a regular file.",
                        path.display()
                    );
                    restore_incomplete(files, previous.as_ref());
                    return Err(match cleanup {
                        Ok(()) => error,
                        Err(cleanup) => cleanup.context(format!("{error:#}")),
                    });
                }
            }
        } else {
            // An unencrypted draft doesn't own any earlier retained key bookkeeping. Keep the
            // old key file on disk (it may still decrypt an existing vault), but stop treating
            // it as this attempt's key.
            files.key = None;
            files.key_written = false;
        }
        let kept_key = files.key.clone();
        if let Err(error) =
            build_config(name, &root_id, origin, key.and(kept_key.clone())).save_new(&config)
        {
            let cleanup = remove_attempt_storage(files);
            restore_incomplete(files, previous.as_ref());
            let error = anyhow::Error::from(error).context(match kept_key {
                Some(key_path) => format!(
                    "Couldn't save the config at {}. The key was saved at {} and kept.",
                    config.display(),
                    key_path.display()
                ),
                None => format!("Couldn't save the config at {}.", config.display()),
            });
            return match cleanup {
                Ok(()) => Err(error),
                Err(cleanup) => Err(cleanup.context(format!("{error:#}"))),
            };
        }
        files.config = Some(config.clone());
        let result = self.finish_created_vault(config, files);
        if result.is_err() && previous.is_some() && files.config.is_none() {
            restore_incomplete(files, previous.as_ref());
        }
        result
    }

    /// Opens the freshly written config before registering it. A config that can't be opened — a
    /// nested-vault origin pointing at a missing config, say — would otherwise leave files on
    /// disk that the locked wizard can neither retry successfully nor remove. Discard what this
    /// creation wrote so the form unlocks and a corrected answer can start again. When the config
    /// opens, keep it for retry if only saving the registry failed.
    fn finish_created_vault(
        &mut self,
        config: PathBuf,
        files: &mut SavedVaultFiles,
    ) -> Result<VaultRegistration> {
        if let Err(error) = Vault::new(config.clone()) {
            return match discard_created_files(files) {
                Ok(()) => Err(error.into()),
                Err(cleanup) => Err(cleanup.context(format!("{error:#}"))),
            };
        }
        let result = self.register_vault_outcome(config.clone());
        if result.is_err() && Vault::new(config).is_err() {
            // Something replaced the config between the check and registration; don't leave
            // behind files that no retry could open.
            if let Err(cleanup) = discard_created_files(files) {
                return Err(cleanup.context("Couldn't clean up the failed vault creation."));
            }
        }
        result
    }

    fn check_creation_name(&self, name: &str, config: &Path) -> Result<()> {
        let disk = Self::read_state(&self.state_path).ok().flatten();
        if name.eq_ignore_ascii_case(LOCAL_VAULT_NAME)
            || self.vault_configs.contains_key(name)
            || disk.is_some_and(|state| state.vault_configs.contains_key(name))
        {
            bail!("A vault named “{name}” already exists. Choose a different name.");
        }
        match std::fs::symlink_metadata(config) {
            Ok(_) => bail!(
                "A vault config already exists at {}. Use Add Existing to register it, or choose a different name.",
                config.display()
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error)
                .with_context(|| format!("Couldn't check the config at {}.", config.display())),
        }
    }
}

/// What is at a key path before this attempt writes it.
enum KeyFileState {
    Missing,
    /// A regular key file holding exactly the confirmed backup key.
    Matches,
    /// A regular file holding a different (or unreadable) key: never overwrite it.
    Different,
    /// A directory, symlink or other non-regular entry: never read or replace it.
    NotRegular,
}

/// Inspects an existing key file without ever exposing its contents. Reusing an already
/// present key is safe only when its parsed key is byte-for-byte the confirmed backup key;
/// the bytes are compared in constant time through `Secret::matches`.
fn inspect_key_file(path: &Path, key: &CryptKey) -> std::io::Result<KeyFileState> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(KeyFileState::Missing);
        }
        Err(error) => return Err(error),
    };
    if !meta.file_type().is_file() {
        return Ok(KeyFileState::NotRegular);
    }
    let text = match fsutil::read_secret_zeroizing(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
            return Ok(KeyFileState::Different);
        }
        Err(error) => return Err(error),
    };
    let parsed = match CryptKey::parse(&text) {
        Ok(parsed) => parsed,
        Err(_) => return Ok(KeyFileState::Different),
    };
    let expected = Secret::from(key.to_text());
    let actual = Secret::from(parsed.to_text());
    Ok(if expected.matches(actual.expose().as_bytes()) {
        KeyFileState::Matches
    } else {
        KeyFileState::Different
    })
}

type IncompleteAttempt = (Option<PathBuf>, Option<PathBuf>, bool);

fn restore_incomplete(files: &mut SavedVaultFiles, previous: Option<&IncompleteAttempt>) {
    if let Some((key, target, key_written)) = previous {
        files.key = key.clone();
        files.target = target.clone();
        files.config = None;
        files.key_written = *key_written;
    }
}

/// Removes an empty managed storage folder created for an unfinished attempt, clearing its
/// record only once the folder is gone (or was already missing), so a failed removal stays
/// visible for a later retry. A kept key is not touched: [`SavedVaultFiles::key`] stays for
/// retrying the config save, and its file on disk is never deleted by these rollbacks.
fn remove_attempt_storage(files: &mut SavedVaultFiles) -> Result<()> {
    let Some(path) = files.storage.clone() else {
        return Ok(());
    };
    match std::fs::remove_dir(&path) {
        Ok(()) => {
            files.storage = None;
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            files.storage = None;
            Ok(())
        }
        Err(error) => bail!(
            "Couldn't remove the unfinished storage folder {}: {error}",
            path.display()
        ),
    }
}

/// Rolls back an attempt that failed while writing its key: no config exists yet, so the
/// attempt's managed folder and target are dropped and the form can be corrected. Any key file
/// already on disk (including a pre-existing collision this write didn't create) is left alone.
fn rollback_failed_key_write(files: &mut SavedVaultFiles) -> Result<()> {
    files.key = None;
    files.key_written = false;
    files.target = None;
    files.config = None;
    remove_attempt_storage(files)
}

/// Drops bookkeeping from an unfinished attempt when the user starts a different vault. The
/// managed folder this attempt created is removed first; if that fails nothing is forgotten.
/// A successfully written key file is kept on disk (its path was reported in the earlier error)
/// rather than silently deleted.
fn discard_incomplete_attempt(files: &mut SavedVaultFiles) -> Result<()> {
    remove_attempt_storage(files)?;
    files.key = None;
    files.key_written = false;
    files.target = None;
    files.config = None;
    Ok(())
}

/// Removes the config, key and managed storage folder recorded as created by a failed creation
/// attempt, then clears the record so the form unlocks and the next attempt starts fresh.
/// Missing paths are ignored; other removal errors are collected and returned after every path
/// has been tried.
fn discard_created_files(files: &mut SavedVaultFiles) -> Result<()> {
    let key = files.key.take();
    let key_written_here = std::mem::take(&mut files.key_written);
    let targets = [
        (files.config.take(), false),
        (if key_written_here { key } else { None }, false),
        (files.storage.take(), true),
    ];
    files.target = None;
    let mut errors = Vec::new();
    for (path, is_dir) in targets {
        let Some(path) = path else { continue };
        let result = if is_dir {
            std::fs::remove_dir(&path)
        } else {
            std::fs::remove_file(&path)
        };
        match result {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => errors.push(format!("{}: {error}", path.display())),
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        bail!(
            "Couldn't remove the files from the failed attempt: {}.",
            errors.join("; ")
        )
    }
}

/// Claims only the managed directory. An existing folder is canonicalized to give the
/// config a stable absolute path, then left untouched.
fn prepare_storage(
    storage: VaultStorage,
    managed: Option<&Path>,
    name: &str,
    files: &mut SavedVaultFiles,
) -> Result<OriginConfig> {
    let origin = match storage {
        VaultStorage::Managed => {
            let parent = managed
                .context("Nimbus couldn't find a data directory. Choose an existing folder.")?;
            let path = parent.join(name);
            if files.storage.as_ref() != Some(&path) {
                std::fs::create_dir_all(parent).with_context(|| {
                    format!("Couldn't prepare Nimbus storage at {}.", parent.display())
                })?;
                std::fs::create_dir(&path).with_context(|| {
                    format!(
                        "Couldn't create a new storage folder at {}.",
                        path.display()
                    )
                })?;
                files.storage = Some(path.clone());
            }
            OriginConfig::Fs { root: path }
        }
        VaultStorage::Existing(path) => {
            let root = path.canonicalize().with_context(|| {
                format!("Couldn't find the selected folder at {}.", path.display())
            })?;
            if !root.is_dir() {
                bail!("Choose a folder for vault storage.");
            }
            OriginConfig::Fs { root }
        }
        VaultStorage::Advanced(origin) => *origin,
    };
    Ok(origin)
}

#[cfg(test)]
#[path = "../tests/vault_management.rs"]
mod tests;
