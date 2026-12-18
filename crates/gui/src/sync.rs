//! State for the Sync panel: which vaults have a sync in flight, and the direction and report of
//! the last one to finish for each. Pure, so it's tested without a session.

use nimbus_vault::vault::SyncReport;
use std::collections::HashMap;

/// The configured vaults a sync can target: every vault except the local working vault, which is
/// the fixed local side of a sync rather than a peer (matching core's case-insensitive name).
pub fn peer_vaults(vaults: &[String]) -> Vec<String> {
    vaults
        .iter()
        .filter(|name| !name.eq_ignore_ascii_case(nimbus_core::app::App::local_vault_name()))
        .cloned()
        .collect()
}

/// Which way a sync ran: a push copies the local working vault into a peer vault, while a pull
/// copies the peer into the local working vault. The destination is therefore the peer for a
/// push and the local vault for a pull, which messages and conflict hints must say correctly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Push,
    Pull,
}

impl Direction {
    /// The verb used in status messages: `"push"` or `"pull"`.
    pub fn verb(self) -> &'static str {
        match self {
            Self::Push => "push",
            Self::Pull => "pull",
        }
    }

    /// The side this direction writes to, named for a sentence about `vault`'s sync.
    pub fn destination(self, vault: &str) -> String {
        match self {
            Self::Push => format!("the vault “{vault}”"),
            Self::Pull => format!(
                "the local working vault “{}”",
                nimbus_core::app::App::local_vault_name()
            ),
        }
    }
}

/// A finished sync: which way it ran and what it reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub direction: Direction,
    pub report: SyncReport,
}

/// What the Sync panel shows: which vaults are mid-sync, and the outcome of the last one that
/// finished for each. The busy count allows overlapping calls for one vault without either
/// finish clearing the other's flag early.
#[derive(Debug, Default)]
pub struct SyncState {
    busy: HashMap<String, usize>,
    outcomes: HashMap<String, Outcome>,
}

impl SyncState {
    /// Marks `vault` as syncing, counting overlapping calls for the same vault.
    pub fn start(&mut self, vault: &str) {
        *self.busy.entry(vault.to_owned()).or_default() += 1;
    }

    /// Records the outcome of one call for `vault` and releases its busy count.
    pub fn finish(&mut self, vault: &str, direction: Direction, report: SyncReport) {
        self.release(vault);
        self.outcomes
            .insert(vault.to_owned(), Outcome { direction, report });
    }

    /// Releases one busy count for `vault` without recording an outcome, for a sync that failed
    /// to run.
    pub fn abandon(&mut self, vault: &str) {
        self.release(vault);
    }

    fn release(&mut self, vault: &str) {
        if let Some(count) = self.busy.get_mut(vault) {
            if *count <= 1 {
                self.busy.remove(vault);
            } else {
                *count -= 1;
            }
        }
    }

    /// Drops the outcome and busy count for a forgotten vault, so re-adding a vault with the
    /// same name starts with no stale report.
    pub fn forget(&mut self, vault: &str) {
        self.busy.remove(vault);
        self.outcomes.remove(vault);
    }

    /// Whether `vault` has a sync in flight.
    pub fn is_busy(&self, vault: &str) -> bool {
        self.busy.contains_key(vault)
    }

    /// The outcome of `vault`'s last finished sync, if it has one.
    pub fn outcome(&self, vault: &str) -> Option<&Outcome> {
        self.outcomes.get(vault)
    }
}

#[cfg(test)]
#[path = "tests/sync.rs"]
mod tests;
