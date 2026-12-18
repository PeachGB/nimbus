//! Push and pull for the Sync panel, through nimbus-core's `App`. A sync touches the whole
//! local vault (or the whole peer), so the answer carries both the [`SyncReport`] and a fresh
//! snapshot of the session for the window to reflect the change in its listings.

use nimbus_core::app::VaultRef;
use nimbus_vault::vault::SyncReport;

use super::{Report, Session, report};
use crate::notice::Failure;

/// What a push or pull did: the sync itself, and the session as it is afterwards.
#[derive(Debug)]
pub struct SyncOutcome {
    pub report: SyncReport,
    pub snapshot: Report,
}

/// The peer and local registrations captured when the user started a sync.
#[derive(Debug, Clone)]
pub struct SyncBindings {
    pub peer: VaultRef,
    pub local: VaultRef,
}

impl Session {
    /// Captures the peer and `LOCAL` registrations now, when the user starts a push or pull.
    pub fn bind_sync(&self, vault: &str) -> anyhow::Result<SyncBindings> {
        let app = self.app();
        Ok(SyncBindings {
            peer: app.bind(vault)?,
            local: app.bind(nimbus_core::app::App::local_vault_name())?,
        })
    }

    /// Pushes the local vault's contents into `vault`, optionally `force`-overwriting files that
    /// are newer there, using the bindings captured when the user started the sync.
    pub async fn push(
        self,
        peer: VaultRef,
        local: VaultRef,
        force: bool,
    ) -> Result<SyncOutcome, Failure> {
        self.sync(peer, local, force, true).await
    }

    /// Pulls `vault`'s contents into the local vault, optionally `force`-overwriting files that
    /// are newer locally, using the bindings captured when the user started the sync.
    pub async fn pull(
        self,
        peer: VaultRef,
        local: VaultRef,
        force: bool,
    ) -> Result<SyncOutcome, Failure> {
        self.sync(peer, local, force, false).await
    }

    async fn sync(
        self,
        peer: VaultRef,
        local: VaultRef,
        force: bool,
        push: bool,
    ) -> Result<SyncOutcome, Failure> {
        let app = self.app();
        let verb = if push { "push" } else { "pull" };
        let outcome = if push {
            app.push_vault_with(&peer, &local, force).await
        } else {
            app.pull_vault_with(&peer, &local, force).await
        };
        let outcome = outcome
            .map_err(|e| Failure::operation(format!("Couldn't {verb} “{}”.", peer.name()), &e))?;
        let mut state = self.state.lock().await;
        let snapshot = report(&mut state, None).await;
        Ok(SyncOutcome {
            report: outcome,
            snapshot,
        })
    }
}

#[cfg(test)]
#[path = "../tests/sync_session.rs"]
mod tests;
