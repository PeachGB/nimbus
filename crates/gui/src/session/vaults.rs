//! Registry writes run outside GPUI and return only registry data. A remote origin
//! can take time to list, so opening a new vault is a separate browser request.

use super::Session;
use crate::notice::Failure;
use nimbus_core::{
    app::App,
    vault_creation::{SavedVaultFiles, VaultDraft},
};
use std::path::PathBuf;

pub struct VaultChange {
    pub result: Result<String, Failure>,
    pub vaults: Vec<String>,
    pub registered: Vec<String>,
    pub warnings: Vec<String>,
    /// The vault name whose earlier registration was replaced by this change (a reload of an
    /// already registered config), when there was one.
    pub replaced: Option<String>,
}

impl Session {
    pub async fn create_vault(
        self,
        draft: VaultDraft,
        mut files: SavedVaultFiles,
    ) -> (VaultChange, SavedVaultFiles) {
        let change = self
            .change_vaults("Couldn't create the vault.", |app| {
                app.create_vault_outcome(draft, &mut files)
                    .map(|outcome| (outcome.name, outcome.replaced))
            })
            .await;
        (change, files)
    }

    pub async fn add_vault(self, path: PathBuf) -> VaultChange {
        self.change_vaults("Couldn't add that vault.", |app| {
            app.register_vault_outcome(path)
                .map(|outcome| (outcome.name, outcome.replaced))
        })
        .await
    }

    pub async fn forget_vault(self, name: String) -> VaultChange {
        self.change_vaults("Couldn't forget that vault.", |app| {
            app.forget_vault(name.clone()).map(|()| (name, false))
        })
        .await
    }

    async fn change_vaults(
        self,
        summary: &str,
        change: impl FnOnce(&mut App) -> anyhow::Result<(String, bool)>,
    ) -> VaultChange {
        let mut state = self.state.lock().await;
        let mut replaced = None;
        let result =
            match change(&mut state.app) {
                Ok((name, was_replaced)) => {
                    if was_replaced {
                        // The old registration's position belonged to the retired vault. Drop it
                        // here too so a report before the reloaded tabs finish cannot reuse it.
                        if state.position.as_ref().is_some_and(|location| {
                            location.vault.as_deref() == Some(name.as_str())
                        }) {
                            state.position = None;
                        }
                        replaced = Some(name.clone());
                    }
                    Ok(name)
                }
                Err(error) => Err(Failure::new(summary, &error)),
            };
        let vaults = state.app.vault_names();
        let registered = state.app.registered_vault_names();
        let warnings = state.app.take_warnings();
        VaultChange {
            result,
            vaults,
            registered,
            warnings,
            replaced,
        }
    }
}
