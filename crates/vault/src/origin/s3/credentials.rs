//! AWS credentials and shared-config profile resolution for the S3 origin.
//!
//! `object_store` knows how to sign with an access key, secret and optional session token, and
//! its builder reads the standard `AWS_*` environment variables. It does **not** read the shared
//! AWS profile files (`~/.aws/credentials` and `~/.aws/config`), so this module fills that gap:
//!
//! - environment credentials win over profiles, as AWS's own tools do;
//! - the profile name comes from the vault config's `profile`, then `AWS_PROFILE`, then
//!   `AWS_DEFAULT_PROFILE`, then `default`; selecting a profile explicitly (through config or
//!   environment) is deliberate and fails at open if that profile is missing or unreadable;
//! - empty environment values are treated as unset, and a session token is only used with the
//!   credential source that supplied its access key and secret (so a stale ambient
//!   `AWS_SESSION_TOKEN` can't attach itself to profile credentials);
//! - credentials come from the `[name]` section of the credentials file (and, as a convenience,
//!   from the same key names in the config file if the credentials file lacks them);
//! - `region` and `endpoint_url` come from `[default]` or `[profile name]` in the config file;
//! - an explicitly selected profile that is missing or unreadable is an error when the vault
//!   opens, while an absent default profile is simply ignored (so env credentials or the
//!   instance role can still be used).
//!
//! The parsing and resolution functions take an [`AwsEnv`] value instead of reading the process
//! environment themselves, so their precedence rules are unit-tested without mutating global
//! state. Secrets never appear in `Debug` output or error messages.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use crate::{VaultResult, error::VaultError};

/// A set of AWS credentials. `Debug` redacts the secret and session token.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct AwsCredentials {
    pub(crate) access_key_id: String,
    pub(crate) secret_access_key: String,
    pub(crate) session_token: Option<String>,
}

impl std::fmt::Debug for AwsCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AwsCredentials")
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &"<redacted>")
            .field(
                "session_token",
                &self.session_token.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

/// The credentials and files from the environment, captured once so resolution can be tested
/// without touching process-wide state. `Debug` never shows the secret or session token.
#[derive(Clone, Default)]
pub(crate) struct AwsEnv {
    pub(crate) access_key_id: Option<String>,
    pub(crate) secret_access_key: Option<String>,
    pub(crate) session_token: Option<String>,
    pub(crate) profile: Option<String>,
    pub(crate) default_profile: Option<String>,
    pub(crate) shared_credentials_file: Option<PathBuf>,
    pub(crate) config_file: Option<PathBuf>,
    pub(crate) region: Option<String>,
    pub(crate) default_region: Option<String>,
    pub(crate) endpoint_url_s3: Option<String>,
    pub(crate) endpoint_url: Option<String>,
    pub(crate) endpoint: Option<String>,
    pub(crate) allow_http: Option<String>,
}

impl std::fmt::Debug for AwsEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AwsEnv")
            .field("access_key_id", &self.access_key_id)
            .field(
                "secret_access_key",
                &self.secret_access_key.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "session_token",
                &self.session_token.as_ref().map(|_| "<redacted>"),
            )
            .field("profile", &self.profile)
            .field("default_profile", &self.default_profile)
            .field("shared_credentials_file", &self.shared_credentials_file)
            .field("config_file", &self.config_file)
            .field("region", &self.region)
            .field("default_region", &self.default_region)
            .field("endpoint_url_s3", &self.endpoint_url_s3)
            .field("endpoint_url", &self.endpoint_url)
            .field("endpoint", &self.endpoint)
            .field("allow_http", &self.allow_http)
            .finish()
    }
}

impl AwsEnv {
    /// Captures the AWS-relevant environment variables. Empty values are treated as unset, the
    /// way the AWS SDKs do.
    pub(crate) fn from_process() -> Self {
        let text = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        AwsEnv {
            access_key_id: text("AWS_ACCESS_KEY_ID"),
            secret_access_key: text("AWS_SECRET_ACCESS_KEY"),
            session_token: text("AWS_SESSION_TOKEN"),
            profile: text("AWS_PROFILE"),
            default_profile: text("AWS_DEFAULT_PROFILE"),
            shared_credentials_file: text("AWS_SHARED_CREDENTIALS_FILE").map(PathBuf::from),
            config_file: text("AWS_CONFIG_FILE").map(PathBuf::from),
            region: text("AWS_REGION"),
            default_region: text("AWS_DEFAULT_REGION"),
            endpoint_url_s3: text("AWS_ENDPOINT_URL_S3"),
            endpoint_url: text("AWS_ENDPOINT_URL"),
            endpoint: text("AWS_ENDPOINT"),
            allow_http: text("AWS_ALLOW_HTTP"),
        }
    }

    /// The credentials from the environment, if any. One key without its secret is a config
    /// mistake worth reporting at open time rather than signing with an empty secret later.
    fn credentials(&self) -> VaultResult<Option<AwsCredentials>> {
        match (&self.access_key_id, &self.secret_access_key) {
            (None, None) => Ok(None),
            (Some(access_key_id), Some(secret_access_key)) => Ok(Some(AwsCredentials {
                access_key_id: credential_value(access_key_id, "AWS_ACCESS_KEY_ID")?,
                secret_access_key: credential_value(secret_access_key, "AWS_SECRET_ACCESS_KEY")?,
                session_token: self
                    .session_token
                    .as_deref()
                    .map(|token| credential_value(token, "AWS_SESSION_TOKEN"))
                    .transpose()?,
            })),
            _ => Err(invalid(
                "AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY must both be set",
            )),
        }
    }
}

/// Validates a credential component before it reaches a request header or signing key: AWS
/// credentials are printable ASCII without whitespace, and malformed control characters would
/// otherwise surface as a late signing/header error instead of failing when the vault opens.
fn credential_value(value: &str, label: &str) -> VaultResult<String> {
    if value.is_empty()
        || value
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || !c.is_ascii())
    {
        return Err(invalid(format!(
            "{label} must be non-empty printable ASCII without whitespace or control characters"
        )));
    }
    Ok(value.to_string())
}

/// One AWS profile's useful settings: credentials (when the profile has a complete key pair),
/// region and endpoint URL.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Profile {
    pub(crate) credentials: Option<AwsCredentials>,
    pub(crate) region: Option<String>,
    pub(crate) endpoint: Option<String>,
}

/// What [`resolve`] chose: the effective credentials (environment first, then profile) plus the
/// profile's config-file region/endpoint.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Resolved {
    pub(crate) credentials: Option<AwsCredentials>,
    pub(crate) region: Option<String>,
    pub(crate) endpoint: Option<String>,
}

/// Parses the simple INI shape shared by `~/.aws/credentials` and `~/.aws/config`.
///
/// Sections are `[name]` (kept trimmed, case-sensitive like AWS profile names); keys are
/// lower-cased; `#` and `;` start comments; values may be surrounded by single or double
/// quotes; CRLF endings are tolerated. Unknown/malformed lines are ignored rather than echoed —
/// these files hold secrets, and an error quoting a line could leak one. Later assignments in a
/// section win, matching most INI readers.
pub(crate) fn parse_ini(text: &str) -> BTreeMap<String, BTreeMap<String, String>> {
    let mut sections: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut current: Option<String> = None;

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[') {
            if let Some(name) = rest.strip_suffix(']') {
                let name = name.trim();
                if !name.is_empty() {
                    sections.entry(name.to_string()).or_default();
                    current = Some(name.to_string());
                }
            }
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let Some(section) = current.as_deref() else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        let value = strip_quotes(value.trim());
        if !value.is_empty() {
            sections
                .entry(section.to_string())
                .or_default()
                .insert(key, value.to_string());
        }
    }
    sections
}

/// Removes one pair of matching single or double quotes, if present.
fn strip_quotes(value: &str) -> &str {
    for quote in ['"', '\''] {
        if let Some(inner) = value
            .strip_prefix(quote)
            .and_then(|v| v.strip_suffix(quote))
        {
            return inner;
        }
    }
    value
}

/// Reads the selected profile from the shared files. Returns `None` for an absent default
/// profile; an explicitly selected profile that can't be found or read is an error.
pub(crate) fn read_profile(
    env: &AwsEnv,
    home: Option<&Path>,
    config_profile: Option<&str>,
) -> VaultResult<Option<Profile>> {
    let (name, explicit) = match config_profile.filter(|p| !p.is_empty()) {
        Some(profile) => (profile, true),
        None => match env.profile.as_deref() {
            Some(profile) => (profile, true),
            None => match env.default_profile.as_deref() {
                Some(profile) => (profile, true),
                None => ("default", false),
            },
        },
    };
    let name = super::validate::profile_name(name)?;
    let name = name.as_str();

    let credentials_path = env
        .shared_credentials_file
        .clone()
        .or_else(|| home.map(|home| home.join(".aws/credentials")));
    let config_path = env
        .config_file
        .clone()
        .or_else(|| home.map(|home| home.join(".aws/config")));

    let credentials_text = read_optional(&credentials_path, explicit, "credentials file", name)?;
    let config_text = read_optional(&config_path, explicit, "config file", name)?;
    let credentials_ini = credentials_text
        .as_deref()
        .map(parse_ini)
        .unwrap_or_default();
    let config_ini = config_text.as_deref().map(parse_ini).unwrap_or_default();

    let credentials_section = credentials_ini.get(name);
    let config_section_name = if name == "default" {
        "default".to_string()
    } else {
        format!("profile {name}")
    };
    let config_section = config_ini.get(&config_section_name);
    if credentials_section.is_none() && config_section.is_none() {
        if explicit {
            return Err(invalid(format!(
                "profile '{name}' was not found in {} or {}",
                describe_path(credentials_path.as_deref()),
                describe_path(config_path.as_deref()),
            )));
        }
        return Ok(None);
    }

    let lookup = |key: &str| -> Option<String> {
        credentials_section
            .and_then(|section| section.get(key).cloned())
            .or_else(|| config_section.and_then(|section| section.get(key).cloned()))
    };
    let access_key_id = lookup("aws_access_key_id");
    let secret_access_key = lookup("aws_secret_access_key");
    let credentials = match (access_key_id, secret_access_key) {
        (None, None) => None,
        (Some(access_key_id), Some(secret_access_key)) => Some(AwsCredentials {
            access_key_id: credential_value(
                &access_key_id,
                &format!("profile '{name}' aws_access_key_id"),
            )?,
            secret_access_key: credential_value(
                &secret_access_key,
                &format!("profile '{name}' aws_secret_access_key"),
            )?,
            session_token: lookup("aws_session_token")
                .map(|token| {
                    credential_value(&token, &format!("profile '{name}' aws_session_token"))
                })
                .transpose()?,
        }),
        (Some(_), None) | (None, Some(_)) => {
            return Err(invalid(format!(
                "profile '{name}' has one of aws_access_key_id/aws_secret_access_key but not \
                 the other"
            )));
        }
    };

    Ok(Some(Profile {
        credentials,
        region: config_section
            .and_then(|section| section.get("region").cloned())
            .or_else(|| credentials_section.and_then(|section| section.get("region").cloned())),
        endpoint: config_section
            .and_then(|section| {
                section
                    .get("endpoint_url")
                    .or_else(|| section.get("endpoint"))
                    .cloned()
            })
            .or_else(|| {
                credentials_section.and_then(|section| {
                    section
                        .get("endpoint_url")
                        .or_else(|| section.get("endpoint"))
                        .cloned()
                })
            }),
    }))
}

/// Resolves the effective credentials and the selected profile's region/endpoint. Environment
/// credentials take precedence over the profile; an explicitly selected profile is still
/// validated so a typo in `profile` fails when the vault opens rather than later.
pub(crate) fn resolve(
    env: &AwsEnv,
    home: Option<&Path>,
    config_profile: Option<&str>,
) -> VaultResult<Resolved> {
    let profile = read_profile(env, home, config_profile)?;
    let credentials = env
        .credentials()?
        .or_else(|| profile.as_ref().and_then(|p| p.credentials.clone()));
    Ok(Resolved {
        credentials,
        region: profile.as_ref().and_then(|p| p.region.clone()),
        endpoint: profile.as_ref().and_then(|p| p.endpoint.clone()),
    })
}

fn read_optional(
    path: &Option<PathBuf>,
    explicit: bool,
    what: &str,
    profile: &str,
) -> VaultResult<Option<String>> {
    let Some(path) = path else {
        return Ok(None);
    };
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) if explicit => Err(invalid(format!(
            "cannot read {what} {} while resolving profile '{profile}': {error}",
            path.display()
        ))),
        // A missing or unreadable default profile is not an error: env credentials or the
        // instance role may supply credentials instead.
        Err(_) => Ok(None),
    }
}

fn describe_path(path: Option<&Path>) -> String {
    path.map(|path| path.display().to_string())
        .unwrap_or_else(|| "the default AWS credentials file".to_string())
}

fn invalid(message: impl std::fmt::Display) -> VaultError {
    VaultError::Generic(format!("s3: {message}"))
}
