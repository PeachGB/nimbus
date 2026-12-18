//! Config and key creation shared by the terminal and graphical wizards.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use nimbus_vault::{
    VaultResult,
    config::{OriginConfig, VaultConfig},
    crypt::{CryptKey, write_key_file},
};

pub mod builder;

/// The answers are ready to serialize once an optional key file has been chosen.
/// The same origin wraps a filesystem, HTTP, command, or nested vault.
pub fn build_config(
    name: String,
    root_id: &str,
    origin: OriginConfig,
    key_file: Option<PathBuf>,
) -> VaultConfig {
    let origin = match key_file {
        Some(key_file) => OriginConfig::Crypt {
            key_file: Some(key_file),
            key_env: None,
            inner: Box::new(origin),
        },
        None => origin,
    };
    let root_id = if root_id.is_empty() {
        Default::default()
    } else {
        root_id.into()
    };
    VaultConfig::new(name, root_id, origin)
}

/// Managed vault names become directory and file names on all supported platforms.
pub fn validate_name(name: &str) -> Result<()> {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|prefix| {
            stem.strip_prefix(prefix).is_some_and(|suffix| {
                matches!(
                    suffix,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        });
    if name.is_empty()
        || name != name.trim()
        || name.ends_with('.')
        || name
            .chars()
            .any(|c| c.is_control() || "\\/:*?\"<>|".contains(c))
        || device
    {
        bail!("Choose a vault name that can be used as a folder name.");
    }
    Ok(())
}

/// Writes a backed-up key to a new owner-only file. A retry can keep referring to the
/// file that was successfully written, even if saving the config failed afterwards.
pub fn write_new_key(path: &Path, key: &CryptKey) -> VaultResult<()> {
    if let Some(parent) = path.parent() {
        create_private_dirs(parent)?;
    }
    write_key_file(path, key)
}
/// Creates `dir` and any missing parents. On Unix each directory this call creates is `0700`,
/// so a new keys directory is private to its owner; an existing directory's mode is never
/// changed. Each level is created on its own, so one that appears meanwhile counts as existing.
fn create_private_dirs(dir: &Path) -> std::io::Result<()> {
    let mut missing: Vec<&Path> = dir
        .ancestors()
        .take_while(|d| !d.as_os_str().is_empty() && !d.exists())
        .collect();
    missing.reverse();
    for level in missing {
        match create_private_dir(level) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            result => result?,
        }
    }
    Ok(())
}

/// Creates the single directory `dir`: on Unix created `0700` by the `mkdir` itself, which the
/// umask can only narrow. No follow-up `chmod`: it would go by path, and a directory swapped
/// for a symlink in between would have the symlink's target changed instead.
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(dir)
    }
    #[cfg(not(unix))]
    std::fs::create_dir(dir)
}

/// Where a new vault's key file is offered to go: `keys/<name>.key` under the config home,
/// next to the `vaults/` directory but apart from it, so copying the vault configs around
/// doesn't copy the keys. Still editable on the key-path step.
pub fn default_key_path(name: &str) -> PathBuf {
    nimbus_vault::config_home()
        .join("keys")
        .join(format!("{name}.key"))
}

/// The storage selected in the desktop wizard. Existing paths are only checked, so
/// choosing a folder doesn't create or change files inside it.
pub enum VaultStorage {
    Managed,
    Existing(PathBuf),
    Advanced(Box<OriginConfig>),
}

/// All the answers for creating a vault. The backup gate lives in core so even a caller
/// passing an encrypted draft directly to `App` must first confirm the key.
pub struct VaultDraft {
    pub name: String,
    pub root_id: String,
    pub storage: VaultStorage,
    pub backup: Option<KeyBackup>,
}

/// A generated key waiting on acknowledgement. It may be displayed or copied to a
/// recovery location while the user decides whether to finish creating the vault.
#[derive(Clone)]
pub struct KeyBackup {
    key: CryptKey,
    confirmed: bool,
}

impl KeyBackup {
    pub fn generate() -> Result<Self> {
        Ok(Self {
            key: CryptKey::generate()?,
            confirmed: false,
        })
    }

    pub fn key(&self) -> &CryptKey {
        &self.key
    }

    pub fn confirm(&mut self) {
        self.confirmed = true;
    }

    pub(crate) fn confirmed_key(&self) -> Result<&CryptKey> {
        if !self.confirmed {
            bail!("Confirm that you saved a backup of the key first.");
        }
        Ok(&self.key)
    }
}

/// The paths written by a creation attempt. Keep this value with its draft so retrying
/// registration doesn't overwrite the config or generate a different key.
#[derive(Default)]
pub struct SavedVaultFiles {
    pub(crate) target: Option<PathBuf>,
    pub(crate) storage: Option<PathBuf>,
    pub(crate) key: Option<PathBuf>,
    /// Whether `key` was written by a nimbus creation attempt (so a failed-config cleanup may
    /// remove it); a matching pre-existing key reused safely is kept even if the attempt fails.
    pub(crate) key_written: bool,
    pub(crate) config: Option<PathBuf>,
}

impl SavedVaultFiles {
    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        [&self.storage, &self.key, &self.config]
            .into_iter()
            .filter_map(|path| path.as_deref())
    }

    /// Whether this attempt already wrote a config and only needs its registration retried.
    /// Until then a form stays editable; a kept key can be retried or replaced by another draft.
    pub fn has_saved_config(&self) -> bool {
        self.config.is_some()
    }
}
