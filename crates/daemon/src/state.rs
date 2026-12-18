use anyhow::{Context, Result, anyhow};
use nimbus_vault::{config::ConfigAdvisory, vault::Vault};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::Arc,
};
use tracing::warn;

use crate::{
    auth::Auth,
    config::{AccessConfig, Config},
    error::ApiError,
    job::JobBoard,
};

/// Who may touch which served vault. Absent `[access]` is [`Access::All`]; a present table is
/// [`Access::Restricted`], where an identity missing from the map (or listing no vaults) sees
/// none, and a listed identity sees only its granted vaults. Identities are matched exactly
/// (case-sensitively); [`AccessConfig::validate_identities`] has already refused keys differing
/// only in case from each other or from a configured identity. Enforcement lives in the request
/// layer (`AppState::vault_for`, `vault_names_for`, `may_see_vault` and the `/jobs` filter);
/// scheduled jobs are operator config and use the unrestricted vault handle directly.
#[derive(Debug, Clone, Default)]
pub enum Access {
    #[default]
    All,
    Restricted(HashMap<String, HashSet<String>>),
}

impl Access {
    /// Builds the access rule from the config, failing startup for an unknown identity (one
    /// `[auth]` cannot produce) or a grant naming a vault this daemon does not serve. A broken
    /// vault config that was skipped while loading counts as not served, so a typo or stale
    /// grant fails loudly instead of silently hiding the vault.
    fn from_config(
        access: Option<&AccessConfig>,
        auth: &Auth,
        served: &HashSet<String>,
    ) -> Result<Self> {
        let Some(access) = access else {
            return Ok(Access::All);
        };
        access.validate_identities(&auth.known_identities())?;
        let mut served_names: Vec<&str> = served.iter().map(String::as_str).collect();
        served_names.sort();
        let mut grants = HashMap::new();
        for (identity, vaults) in &access.0 {
            let mut allowed = HashSet::new();
            for vault in vaults {
                if !served.contains(vault) {
                    let hint = if served_names.is_empty() {
                        String::from("no vaults are being served")
                    } else {
                        format!("served vaults: {}", served_names.join(", "))
                    };
                    return Err(anyhow!(
                        "access: identity '{identity}': vault '{vault}' is not served by this \
                         daemon — {hint}"
                    ));
                }
                allowed.insert(vault.clone());
            }
            grants.insert(identity.clone(), allowed);
        }
        Ok(Access::Restricted(grants))
    }

    fn allows(&self, identity: &str, vault: &str) -> bool {
        match self {
            Access::All => true,
            Access::Restricted(grants) => grants
                .get(identity)
                .is_some_and(|allowed| allowed.contains(vault)),
        }
    }
}

#[derive(Clone)]
pub struct AppState {
    /// Shared (`Arc`) so scheduled jobs keep their vault for the daemon's lifetime while HTTP
    /// handlers borrow the same instance, without cloning a `Vault` per job.
    vaults: Arc<HashMap<String, Arc<Vault>>>,
    access: Access,
    pub read_only: bool,
    pub auth: Arc<Auth>,
    /// In-memory job statuses served by `GET /jobs`; the scheduler registers and updates into
    /// this same board.
    jobs: JobBoard,
}

impl AppState {
    pub fn load(config: &Config) -> Result<Self> {
        // First, so a bad token file stops startup before any vault is opened.
        let auth = config.auth.resolve()?;
        let vaults: HashMap<String, Arc<Vault>> = load_vaults(&config.vaults_path)?
            .into_iter()
            .map(|(name, vault)| (name, Arc::new(vault)))
            .collect();
        let served: HashSet<String> = vaults.keys().cloned().collect();
        let access = Access::from_config(config.access.as_ref(), &auth, &served)?;
        Ok(AppState {
            vaults: Arc::new(vaults),
            access,
            read_only: config.read_only,
            auth: Arc::new(auth),
            jobs: JobBoard::default(),
        })
    }

    #[cfg(test)]
    pub fn from_parts(vaults: HashMap<String, Vault>, read_only: bool, auth: Auth) -> Self {
        Self::from_parts_with_access(vaults, read_only, auth, None)
            .expect("unrestricted test state is always valid")
    }

    #[cfg(test)]
    pub fn from_parts_with_access(
        vaults: HashMap<String, Vault>,
        read_only: bool,
        auth: Auth,
        access: Option<AccessConfig>,
    ) -> Result<Self> {
        let served: HashSet<String> = vaults.keys().cloned().collect();
        let access = Access::from_config(access.as_ref(), &auth, &served)?;
        let vaults = vaults
            .into_iter()
            .map(|(name, vault)| (name, Arc::new(vault)))
            .collect();
        Ok(AppState {
            vaults: Arc::new(vaults),
            access,
            read_only,
            auth: Arc::new(auth),
            jobs: JobBoard::default(),
        })
    }

    /// A served vault by name, without applying per-identity access. Used by the scheduler and
    /// internal checks; HTTP handlers go through [`Self::vault_for`].
    pub fn vault(&self, name: &str) -> Result<&Vault, ApiError> {
        self.vaults
            .get(name)
            .map(Arc::as_ref)
            .ok_or_else(|| ApiError::UnknownVault(name.to_string()))
    }

    /// The vault named `name` if `identity` may see it: a `403` when the vault exists but isn't
    /// granted (or the identity isn't listed), and a `404` when the vault isn't served at all
    /// and the caller's access list doesn't mention it (with `[access]` absent, all vaults are
    /// visible so this is the only error). To avoid disclosing vault existence, an ungranted
    /// name is refused before the lookup whenever `[access]` is present.
    pub fn vault_for(&self, identity: &str, name: &str) -> Result<&Vault, ApiError> {
        if !self.access.allows(identity, name) {
            return Err(ApiError::ForbiddenVault(name.to_string()));
        }
        self.vault(name)
    }

    /// A shared handle to a served vault, for the scheduler to hold across runs.
    pub fn shared_vault(&self, name: &str) -> Option<Arc<Vault>> {
        self.vaults.get(name).cloned()
    }

    /// The shared job board behind `GET /jobs`.
    pub fn jobs(&self) -> &JobBoard {
        &self.jobs
    }

    /// Every served vault name, sorted. Used by logs and the scheduler's error hints; not the
    /// HTTP index, which filters through [`Self::vault_names_for`].
    pub fn vault_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.vaults.keys().cloned().collect();
        names.sort();
        names
    }

    /// The served vault names `identity` may see, sorted.
    pub fn vault_names_for(&self, identity: &str) -> Vec<String> {
        self.vault_names()
            .into_iter()
            .filter(|name| self.access.allows(identity, name))
            .collect()
    }

    /// Whether `identity` may see the served vault `name`. The same rule as
    /// [`Self::vault_for`] and [`Self::vault_names_for`], used to keep `GET /jobs` to the jobs
    /// for the caller's granted vaults.
    pub fn may_see_vault(&self, identity: &str, name: &str) -> bool {
        self.access.allows(identity, name)
    }

    pub fn ensure_writable(&self) -> Result<(), ApiError> {
        match self.read_only {
            true => Err(ApiError::ReadOnly),
            false => Ok(()),
        }
    }
}

fn load_vaults(dir: &Path) -> Result<HashMap<String, Vault>> {
    let entries = std::fs::read_dir(dir)
        .with_context(|| format!("reading vaults directory {}", dir.display()))?;

    let mut vaults: HashMap<String, Vault> = HashMap::new();
    let mut sources: HashMap<String, std::path::PathBuf> = HashMap::new();

    for entry in entries {
        let path = entry
            .with_context(|| format!("reading an entry of {}", dir.display()))?
            .path();
        if path.extension().and_then(|e| e.to_str()) != Some("toml") {
            continue;
        }

        let vault = match Vault::new(path.clone()) {
            Ok(vault) => vault,
            Err(e) => {
                warn!(path = %path.display(), "skipping vault config: {e}");
                continue;
            }
        };
        warn_about(&path, vault.advisories());

        let name = vault.get_name().clone();
        if let Some(previous) = sources.get(&name) {
            return Err(anyhow!(
                "two vault configs claim the name '{name}': {} and {}",
                previous.display(),
                path.display()
            ));
        }
        sources.insert(name.clone(), path);
        vaults.insert(name, vault);
    }

    Ok(vaults)
}

/// Logs the advisories gathered when the vault at `path` was opened. Every one matters on a
/// server: an encrypted vault served from here (directly or wrapped in another vault) means
/// this host holds the key and serves plaintext, which defeats encryption at rest against
/// whoever runs the host.
fn warn_about(path: &Path, advisories: &[ConfigAdvisory]) {
    for advisory in advisories {
        match advisory {
            ConfigAdvisory::Encrypted => warn!(
                path = %path.display(),
                "{advisory}. For storage the server can't read, keep the crypt vault on the \
                 client and point its inner origin at this daemon"
            ),
            _ => warn!(path = %path.display(), "{advisory}"),
        }
    }
}

#[cfg(test)]
#[path = "tests/state.rs"]
mod tests;
