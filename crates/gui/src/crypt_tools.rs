//! The standalone crypt tools in the Tools menu: writing a new encryption key file and
//! decrypting one stored object straight from its file. Neither needs a vault, session or
//! config to open; they call `nimbus_vault::crypt::file` directly and use the same wording as
//! `nimbus-cli`'s offline commands in `crates/cli/src/offline.rs`.

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use nimbus_vault::{
    crypt::{CryptKey, decrypt_file, write_key_file},
    error::VaultError,
};

/// What creating a key warns about: the one thing a user must not get wrong. Matches the CLI's
/// `KEY_LOSS_WARNING`.
pub const KEY_LOSS_WARNING: &str = "\
Anyone with this key can read what it encrypts, and without it no one can, you included:
losing the key loses the data. Back it up now, somewhere other than the vault's storage
(a password manager, say). Keep the file private; nimbus warns if other users can read it.";

/// Writes the generated and backed-up `key` to a new file at `path`. An existing path is
/// refused, never replaced: overwriting a key file would lose whatever was encrypted with it.
pub fn write_new_key(path: &Path, key: &CryptKey) -> Result<()> {
    write_key_file(path, key).map_err(|error| match error {
        VaultError::Io(error) if error.kind() == std::io::ErrorKind::AlreadyExists => anyhow!(
            "{} already exists; Nimbus never replaces a key file, since that would lose whatever \
             was encrypted with it",
            path.display()
        ),
        error => anyhow!("{error}"),
    })
}

/// The answers the Decrypt dialog collects, one for each `nimbus-cli decrypt` option. Exactly
/// one of `key_file` and `key_env` names where the key is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecryptRequest {
    pub input: PathBuf,
    pub output: PathBuf,
    pub key_file: Option<PathBuf>,
    pub key_env: Option<String>,
    /// Replace an existing `output` file (the CLI's `--force`).
    pub replace: bool,
}

/// Decrypts `request.input` into `request.output` and returns the plaintext size. Nothing is
/// written unless the whole object checks out (see [`nimbus_vault::crypt::file::decrypt_file`]).
pub async fn decrypt(request: DecryptRequest) -> Result<u64> {
    let key = CryptKey::load(request.key_file.as_deref(), request.key_env.as_deref())
        .map_err(|error| anyhow!("{error}"))?;
    match decrypt_file(&key, &request.input, &request.output, request.replace).await {
        Ok(size) => Ok(size),
        Err(VaultError::Io(error)) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(anyhow!(
                "{} already exists; turn on Replace to replace it",
                request.output.display()
            ))
        }
        Err(error) => Err(anyhow!("decrypting {}: {error}", request.input.display())),
    }
}

#[cfg(test)]
#[path = "tests/crypt_tools.rs"]
mod tests;
