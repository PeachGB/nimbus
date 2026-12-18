use anyhow::{Context, Result, anyhow};
use clap::Parser;
use nimbus_core::session_manager::{identity_collision_key, validate_identity};
use nimbus_vault::{
    fsutil::{config_dir, resolve_against},
    secret::Secret,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    net::SocketAddr,
    path::{Path, PathBuf},
};
use tracing::{info, warn};

use crate::{auth::AuthConfig, schedule::Schedule};

pub const CONFIG_FILE_NAME: &str = "daemon_config.toml";

const DEFAULT_BIND: &str = "127.0.0.1:8080";

const GENERATED_HEADER: &str = "\
# Written by nimbus-daemon on first run: every value below is what it would have used anyway.
# Edit it, or delete the file and it gets written again.
";

/// Command-line overrides.
///
/// Every setting that also lives in the config file is an `Option`, so "not passed" stays
/// distinguishable from "passed a value that happens to equal the default" — that's what makes
/// the `flags > file > defaults` precedence in [`Config::merge`] work.
#[derive(Parser, Debug, Default)]
#[command(version, about = "Serves a directory of nimbus vaults over HTTP")]
pub struct Args {
    /// Config file to read (default: daemon_config.toml in the config home)
    #[arg(short, long, value_name = "FILE")]
    pub config: Option<PathBuf>,
    /// Directory scanned for `*.toml` vault configs
    #[arg(long, value_name = "DIR")]
    pub vaults: Option<PathBuf>,
    /// Address to listen on
    #[arg(short, long, value_name = "ADDR")]
    pub bind: Option<SocketAddr>,
    /// Refuse every write from the HTTP API (put/send/delete/rename). Scheduled jobs still
    /// run. Can only be turned on here, never off
    #[arg(long)]
    pub read_only: bool,
    /// Require this bearer token, replacing whatever `[auth]` says
    #[arg(long, value_name = "TOKEN")]
    pub token: Option<Secret>,
    /// Serve HTTPS with this PEM certificate chain; needs --tls-key. Replaces `[tls]`
    #[arg(long, value_name = "FILE", requires = "tls_key")]
    pub tls_cert: Option<PathBuf>,
    /// The PEM private key for --tls-cert; needs --tls-cert
    #[arg(long, value_name = "FILE", requires = "tls_cert")]
    pub tls_key: Option<PathBuf>,
}

/// The `[tls]` table: a PEM certificate chain and its private key. Its presence is what turns
/// HTTPS on; without it the daemon serves plain HTTP exactly as before.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TlsConfig {
    /// The certificate chain, leaf first, in PEM.
    pub cert_file: PathBuf,
    /// The private key for the leaf certificate, in PEM.
    pub key_file: PathBuf,
}

/// A `[[jobs]]` entry: a periodic `push` or `pull` between a served vault and a remote
/// origin config file.
///
/// The table is plain data; the scheduler validates it (names, schedule, vault) and builds the
/// remote origin once at startup before the daemon binds.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct JobConfig {
    /// Unique, non-empty name used to identify the job in logs and `GET /jobs`.
    pub name: String,
    /// The `name` of a vault this daemon serves.
    pub vault: String,
    /// Path to an origin config TOML file, read like `OriginConfig::from_file`. Relative
    /// paths resolve against the daemon config file's directory.
    pub remote: PathBuf,
    /// Which way objects move: `"push"` or `"pull"`. Kept as a string in the raw config so
    /// validation can name the offending job and field (TOML parse errors deliberately never
    /// echo values); [`Direction::parse`] turns it into the runtime enum.
    pub direction: String,
    /// 5-field cron expression, evaluated in the host's local time (see [`Schedule`]).
    pub schedule: String,
    /// Pass `SyncOptions { force: true }`, overwriting destination files that are newer
    /// instead of reporting them as conflicts. Defaults to `false`: conflicts are never
    /// resolved automatically.
    #[serde(default)]
    pub force: bool,
}

/// The direction of a scheduled sync, spelled `"push"` or `"pull"` in `daemon_config.toml`
/// and in `GET /jobs`.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Push,
    Pull,
}

impl Direction {
    /// Parses the configured `direction` value, refusing anything other than `"push"` or
    /// `"pull"` with a plain message that names the field and the accepted values.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "push" => Ok(Direction::Push),
            "pull" => Ok(Direction::Pull),
            _ => Err(anyhow!(
                "invalid `direction`: expected \"push\" or \"pull\""
            )),
        }
    }
}

impl std::fmt::Display for Direction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Direction::Push => "push",
            Direction::Pull => "pull",
        })
    }
}

impl JobConfig {
    /// Resolves the job's relative `remote` path against `dir`, the daemon config file's
    /// directory. Everything inside the remote config resolves against that file's own
    /// directory when it is opened, as everywhere else.
    fn relative_to(self, dir: &Path) -> Self {
        JobConfig {
            remote: resolve_against(dir, self.remote),
            ..self
        }
    }
}

/// Checks the parts of each job that don't depend on the vaults being loaded. Vault names and
/// remote origin files are checked by the scheduler before the daemon binds.
pub(crate) fn validate_jobs(jobs: &[JobConfig]) -> Result<()> {
    let mut seen: HashSet<&str> = HashSet::new();
    for (index, job) in jobs.iter().enumerate() {
        let label = if job.name.trim().is_empty() {
            format!("job #{}", index + 1)
        } else {
            format!("job '{}'", job.name)
        };
        if job.name.trim().is_empty() {
            return Err(anyhow!("{label}: `name` must not be empty"));
        }
        if !seen.insert(job.name.as_str()) {
            return Err(anyhow!(
                "two [[jobs]] entries are named '{}': job names must be unique",
                job.name
            ));
        }
        if job.vault.trim().is_empty() {
            return Err(anyhow!(
                "{label}: `vault` must name a vault this daemon serves"
            ));
        }
        if job.remote.as_os_str().is_empty() {
            return Err(anyhow!(
                "{label}: `remote` must be the path to an origin config TOML file"
            ));
        }
        Direction::parse(&job.direction).map_err(|error| anyhow!("{label}: {error}"))?;
        Schedule::parse(&job.schedule)
            .map_err(|error| anyhow!("{label}: `schedule`: {error:#}"))?;
    }
    Ok(())
}

/// The `[access]` table: a map from identity name to the vault names that identity may see.
///
/// Absent means every authenticated identity may use every served vault (the behaviour of
/// configs written before identities existed). Present means default-deny: an identity not
/// listed sees no vaults, and each listed identity sees only its granted vaults. A key naming
/// an identity not configured in `[auth]`, or a vault not served by this daemon, stops startup
/// with an error naming it. Keys are matched against `[auth]` case-sensitively, and two keys
/// that differ only in case are refused as duplicates on every platform (identity names become
/// directories, which collide case-insensitively on Windows and macOS).
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(transparent)]
pub struct AccessConfig(pub BTreeMap<String, Vec<String>>);

impl AccessConfig {
    /// Checks identity names and that every identity is one `[auth]` can authenticate as.
    /// Keys must be unique even case-insensitively and match a configured identity exactly.
    /// Unknown vault names need the loaded vaults, so [`crate::state::AppState::load`] checks
    /// those before the daemon binds.
    pub fn validate_identities(&self, known: &HashSet<String>) -> Result<()> {
        let mut seen: HashMap<String, &str> = HashMap::new();
        for (identity, vaults) in &self.0 {
            validate_identity(identity)
                .map_err(|error| anyhow!("access: identity '{identity}': {error}"))?;
            let key = identity_collision_key(identity);
            if let Some(previous) = seen.get(&key) {
                return Err(anyhow!(
                    "access: identities '{previous}' and '{identity}' differ only in case: \
                     identity names must be unique even on case-insensitive filesystems"
                ));
            }
            seen.insert(key, identity.as_str());
            if !known.contains(identity) {
                if let Some(configured) = known
                    .iter()
                    .find(|name| identity_collision_key(name) == identity_collision_key(identity))
                {
                    return Err(anyhow!(
                        "access: identity '{identity}' differs only in case from configured \
                         identity '{configured}': identity names are matched case-sensitively"
                    ));
                }
                let hint = if known.len() == 1 {
                    let only = known.iter().next().map(String::as_str).unwrap_or("");
                    format!(" (the only configured identity is '{only}')")
                } else {
                    let mut names: Vec<&str> = known.iter().map(String::as_str).collect();
                    names.sort();
                    format!(" (configured identities: {})", names.join(", "))
                };
                return Err(anyhow!(
                    "access: identity '{identity}' is not configured in [auth]{hint}"
                ));
            }
            for vault in vaults {
                if vault.trim().is_empty() {
                    return Err(anyhow!(
                        "access: identity '{identity}': a grant must name a vault, not an empty string"
                    ));
                }
            }
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize, Debug, Default)]
#[serde(deny_unknown_fields)]
pub struct FileConfig {
    pub vaults_path: Option<PathBuf>,
    pub bind: Option<SocketAddr>,
    pub read_only: Option<bool>,
    /// Lets a bearer token travel over plain HTTP on a non-loopback address (see
    /// [`Config::validate`]). File only, with no flag, so turning it on is a deliberate edit.
    /// Kept above the tables: TOML needs plain values before any table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_insecure_http: Option<bool>,
    pub auth: Option<AuthConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls: Option<TlsConfig>,
    /// Per-identity vault grants; absent means every identity may use every served vault.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<AccessConfig>,
    /// Periodic syncs. Last because it serializes as an array of tables (`[[jobs]]`), which
    /// TOML requires after every plain value and table in the file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jobs: Vec<JobConfig>,
}

#[derive(Debug)]
pub struct Config {
    pub vaults_path: PathBuf,
    pub bind: SocketAddr,
    pub read_only: bool,
    pub auth: AuthConfig,
    /// `Some` when serving HTTPS.
    pub tls: Option<TlsConfig>,
    pub allow_insecure_http: bool,
    /// Per-identity vault grants; `None` means unrestricted.
    pub access: Option<AccessConfig>,
    /// Validated scheduled syncs; empty disables the scheduler.
    pub jobs: Vec<JobConfig>,
}

pub fn default_config_path() -> PathBuf {
    nimbus_vault::config_home().join(CONFIG_FILE_NAME)
}

fn default_bind() -> SocketAddr {
    DEFAULT_BIND.parse().expect("valid default bind address")
}

impl TlsConfig {
    /// Resolves relative `cert_file` and `key_file` against `dir`, the config file's directory.
    fn relative_to(self, dir: &Path) -> Self {
        TlsConfig {
            cert_file: resolve_against(dir, self.cert_file),
            key_file: resolve_against(dir, self.key_file),
        }
    }
}

impl FileConfig {
    /// Resolves the file's relative paths (`vaults_path`, `[tls]`, `[auth]`'s `token_file`,
    /// each `[[jobs]]` `remote`) against `dir`, the directory holding the config file.
    /// Absolute paths are untouched.
    fn relative_to(self, dir: &Path) -> Self {
        FileConfig {
            vaults_path: self.vaults_path.map(|path| resolve_against(dir, path)),
            tls: self.tls.map(|tls| tls.relative_to(dir)),
            auth: self.auth.map(|auth| auth.relative_to(dir)),
            jobs: self
                .jobs
                .into_iter()
                .map(|job| job.relative_to(dir))
                .collect(),
            ..self
        }
    }

    fn initial() -> Self {
        FileConfig {
            vaults_path: Some(nimbus_vault::config::VaultConfig::default_dir()),
            bind: Some(default_bind()),
            read_only: Some(false),
            allow_insecure_http: None,
            auth: Some(AuthConfig::default()),
            tls: None,
            access: None,
            jobs: Vec::new(),
        }
    }

    fn write(&self, path: &Path) -> Result<()> {
        let body = toml::to_string_pretty(self).context("serializing the default config")?;
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        // Atomic, so an interrupted first run can't leave a truncated config that every later
        // start fails to parse. The generated default never holds a token (`--token` is merged
        // in memory only), but a config with one inline is kept private anyway.
        let mode = self
            .auth
            .as_ref()
            .is_some_and(AuthConfig::holds_secret)
            .then_some(0o600);
        nimbus_vault::fsutil::atomic_write(
            path,
            format!("{GENERATED_HEADER}\n{body}").as_bytes(),
            mode,
        )
        .with_context(|| format!("writing {}", path.display()))?;

        if let Some(vaults) = &self.vaults_path {
            std::fs::create_dir_all(vaults)
                .with_context(|| format!("creating {}", vaults.display()))?;
        }
        Ok(())
    }
}

impl Config {
    pub fn resolve(args: &Args) -> Result<Self> {
        let (path, explicit) = match &args.config {
            Some(path) => (path.clone(), true),
            None => (default_config_path(), false),
        };

        let file = if path.exists() {
            let raw = std::fs::read_to_string(&path)
                .with_context(|| format!("reading {}", path.display()))?;
            nimbus_vault::parse::parse_toml(&raw, &path)?
        } else if explicit {
            return Err(anyhow!("no config file at {}", path.display()));
        } else {
            let initial = FileConfig::initial();
            match initial.write(&path) {
                Ok(()) => info!("wrote a default config to {}", path.display()),
                Err(e) => warn!("continuing with the defaults: {e:#}"),
            }
            initial
        };

        Self::merge(file, args, &path)
    }

    /// Combines the file at `config_path` with the flags, flags winning. Relative paths from
    /// the file resolve against the file's directory, so they don't depend on where the daemon
    /// was started; paths given as flags (`--vaults`, `--tls-cert`, `--tls-key`) stay relative
    /// to the current directory, like any command-line path.
    pub fn merge(file: FileConfig, args: &Args, config_path: &Path) -> Result<Self> {
        // Before path resolution rewrites an empty `remote` into the config directory.
        validate_jobs(&file.jobs)?;
        let file = file
            .relative_to(&config_dir(config_path).with_context(|| {
                format!("resolving the directory of {}", config_path.display())
            })?);
        let vaults_path = args.vaults.clone().or(file.vaults_path).ok_or_else(|| {
            anyhow!(
                "no vaults directory configured: set `vaults_path` in {} or pass --vaults",
                config_path.display()
            )
        })?;

        let auth = match &args.token {
            Some(token) => AuthConfig::Bearer {
                name: None,
                token: Some(token.clone()),
                token_file: None,
                token_env: None,
            },
            None => file.auth.unwrap_or_default(),
        };
        // Validate identity names and `[access]` grants against the identities this auth can
        // produce, before reading any token file or binding. Unknown vault names are checked
        // in `AppState::load`.
        let known_identities = auth.known_identities()?;
        if let Some(access) = &file.access {
            access.validate_identities(&known_identities)?;
        }

        // Both flags or neither: clap enforces it on the command line, and this catches an
        // `Args` built any other way.
        let tls = match (&args.tls_cert, &args.tls_key) {
            (Some(cert_file), Some(key_file)) => Some(TlsConfig {
                cert_file: cert_file.clone(),
                key_file: key_file.clone(),
            }),
            (None, None) => file.tls,
            _ => return Err(anyhow!("--tls-cert and --tls-key must be given together")),
        };

        Ok(Config {
            vaults_path,
            bind: args.bind.or(file.bind).unwrap_or_else(default_bind),
            read_only: args.read_only || file.read_only.unwrap_or(false),
            auth,
            tls,
            allow_insecure_http: file.allow_insecure_http.unwrap_or(false),
            access: file.access,
            jobs: file.jobs,
        })
    }

    /// Checks the settings that are unsafe together, before anything is bound. Returns the
    /// warnings to log, or an error when the daemon must not start.
    ///
    /// The one hard rule: a bearer token sent over plain HTTP on a non-loopback address can be
    /// read by anyone on the path, so that combination is refused unless the config file says
    /// `allow_insecure_http = true` (for a deployment behind a TLS-terminating proxy on the
    /// same private network, say). `0.0.0.0` and `::` are not loopback. With no
    /// authentication on a non-loopback address the daemon still starts, with a warning.
    pub fn validate(&self) -> Result<Vec<String>> {
        let mut warnings = Vec::new();
        let exposed = !self.bind.ip().is_loopback();
        // Every non-open scheme here sends a bearer token, single or per-user.
        let bearer = !self.auth.is_open();
        if exposed && bearer && self.tls.is_none() {
            if !self.allow_insecure_http {
                return Err(anyhow!(
                    "refusing to serve a bearer token over plain HTTP on {}: anyone between a \
                     client and this host could read it. Configure [tls] (or --tls-cert and \
                     --tls-key), bind to a loopback address behind a TLS-terminating proxy, or \
                     set allow_insecure_http = true in the config file if you accept the risk",
                    self.bind
                ));
            }
            warnings.push(format!(
                "allow_insecure_http is set: the bearer token travels unencrypted to {}",
                self.bind
            ));
        }
        if exposed && self.auth.is_open() {
            warnings.push(format!(
                "listening on {} with no authentication configured — anyone who can reach this \
                 port can read{} these vaults",
                self.bind,
                if self.read_only { "" } else { " and write" }
            ));
        }
        Ok(warnings)
    }
}

#[cfg(test)]
#[path = "tests/config.rs"]
mod tests;
