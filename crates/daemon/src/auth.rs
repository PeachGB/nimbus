use anyhow::{Context, Result, anyhow};
use axum::{
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use nimbus_core::session_manager::{identity_collision_key, validate_identity};
use nimbus_vault::secret::Secret;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use crate::{error::ErrorBody, state::AppState};

/// One named bearer token inside a `[auth] type = "users"` table.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct UserTokenConfig {
    /// The identity this token authenticates as. Must be a safe directory name: see
    /// `nimbus_core::session_manager::validate_identity`.
    pub name: String,
    /// The token, written out in the config.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<Secret>,
    /// Name of an environment variable holding the token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_env: Option<String>,
    /// Path to a file holding only the token; a trailing newline is not part of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_file: Option<PathBuf>,
}

/// The `[auth]` table as written in the config file. [`AuthConfig::resolve`] turns it into the
/// [`Auth`] the server checks requests against.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AuthConfig {
    /// Every request is served as the anonymous identity.
    #[default]
    None,
    /// A single shared bearer token: exactly one of `token`, `token_env`, or `token_file`. The
    /// optional `name` gives the identity requests authenticate as; it defaults to `"bearer"`
    /// so configs written before named identities still work unchanged.
    Bearer {
        /// Identity name for this token; `"bearer"` when omitted.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// The token, written out in the config.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token: Option<Secret>,
        /// Name of an environment variable holding the token.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token_env: Option<String>,
        /// Path to a file holding only the token; a trailing newline is not part of it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token_file: Option<PathBuf>,
    },
    /// Several named bearer tokens, one per identity:
    ///
    /// ```toml
    /// [auth]
    /// type = "users"
    /// [[auth.users]]
    /// name = "alice"
    /// token_file = "/etc/nimbus/alice.token"
    /// [[auth.users]]
    /// name = "bob"
    /// token = "s3cr3t"
    /// ```
    Users {
        /// One entry per identity; names must be safe directory names and unique even
        /// case-insensitively (see [`validate_user_names`]).
        users: Vec<UserTokenConfig>,
    },
}

/// Validates the `[[auth.users]]` names and returns them in config order.
///
/// Names must be safe directory names and unique, including case-insensitively: identity names
/// are matched case-sensitively, but two names differing only in ASCII case would map to one
/// directory on Windows or macOS. Rejecting that collision on every platform keeps a config
/// that works on Linux from breaking (or sharing state) after being copied to one of those.
fn validate_user_names(users: &[UserTokenConfig]) -> Result<Vec<String>> {
    if users.is_empty() {
        return Err(anyhow!("auth: `users` must list at least one named token"));
    }
    let mut seen: HashMap<String, &str> = HashMap::new();
    let mut names = Vec::with_capacity(users.len());
    for user in users {
        validate_identity(&user.name)
            .map_err(|error| anyhow!("auth: user '{}': {error}", user.name))?;
        let key = identity_collision_key(&user.name);
        if let Some(previous) = seen.get(&key) {
            if *previous == user.name {
                return Err(anyhow!(
                    "auth: two users are named '{}': identity names must be unique",
                    user.name
                ));
            }
            return Err(anyhow!(
                "auth: users '{previous}' and '{}' differ only in case: identity names must be \
                 unique even on case-insensitive filesystems",
                user.name
            ));
        }
        seen.insert(key, user.name.as_str());
        names.push(user.name.clone());
    }
    Ok(names)
}

impl AuthConfig {
    /// Reads the secret(s). Called once at startup; the token is not re-read on SIGHUP.
    /// Multiple sources or none, an unreadable source, an empty token, duplicate user names
    /// (including names differing only in case), duplicate tokens across different users, and
    /// unsafe identity names are errors, and any error about a file names it.
    pub fn resolve(&self) -> Result<Auth> {
        match self {
            AuthConfig::None => Ok(Auth::None),
            AuthConfig::Bearer {
                name,
                token,
                token_env,
                token_file,
            } => {
                let identity = bearer_identity(name.as_deref())?;
                let token = resolve_secret(
                    token.as_ref(),
                    token_env.as_deref(),
                    token_file.as_deref(),
                    "auth",
                )?;
                match name {
                    None => Ok(Auth::Bearer { token }),
                    Some(_) => Ok(Auth::Named {
                        users: vec![NamedToken {
                            name: identity,
                            token,
                        }],
                    }),
                }
            }
            AuthConfig::Users { users } => {
                validate_user_names(users)?;
                let mut resolved = Vec::with_capacity(users.len());
                for user in users {
                    let label = format!("auth user '{}'", user.name);
                    let token = resolve_secret(
                        user.token.as_ref(),
                        user.token_env.as_deref(),
                        user.token_file.as_deref(),
                        &label,
                    )?;
                    resolved.push(NamedToken {
                        name: user.name.clone(),
                        token,
                    });
                }
                refuse_duplicate_tokens(&resolved)?;
                Ok(Auth::Named { users: resolved })
            }
        }
    }

    /// The identity names this config will authenticate, without reading any secret. Used to
    /// validate `[access]` at config load. Validates the names themselves too, so a bad name
    /// fails with a clear message even before startup resolves tokens.
    pub fn known_identities(&self) -> Result<HashSet<String>> {
        match self {
            AuthConfig::None => Ok(HashSet::from([String::from("anonymous")])),
            AuthConfig::Bearer { name, .. } => {
                Ok(HashSet::from([bearer_identity(name.as_deref())?]))
            }
            AuthConfig::Users { users } => Ok(validate_user_names(users)?.into_iter().collect()),
        }
    }

    pub fn describe(&self) -> &'static str {
        match self {
            AuthConfig::None => "none",
            AuthConfig::Bearer {
                token_file: Some(_),
                ..
            } => "bearer token file",
            AuthConfig::Bearer { .. } => "bearer token",
            AuthConfig::Users { users } => {
                if users.iter().any(|user| user.token_file.is_some()) {
                    "named bearer token files"
                } else {
                    "named bearer tokens"
                }
            }
        }
    }

    /// Resolves a relative `token_file` against `dir`, the config file's directory. An inline
    /// token has no path, so it is untouched.
    pub fn relative_to(self, dir: &Path) -> Self {
        match self {
            AuthConfig::Bearer {
                name,
                token,
                token_env,
                token_file,
            } => AuthConfig::Bearer {
                name,
                token,
                token_env,
                token_file: token_file.map(|path| nimbus_vault::fsutil::resolve_against(dir, path)),
            },
            AuthConfig::Users { users } => AuthConfig::Users {
                users: users
                    .into_iter()
                    .map(|user| UserTokenConfig {
                        token_file: user
                            .token_file
                            .map(|path| nimbus_vault::fsutil::resolve_against(dir, path)),
                        ..user
                    })
                    .collect(),
            },
            none => none,
        }
    }

    pub fn is_open(&self) -> bool {
        matches!(self, AuthConfig::None)
    }

    /// Whether the table holds a secret inline, so a config file containing it is written 0600.
    pub fn holds_secret(&self) -> bool {
        match self {
            AuthConfig::None => false,
            AuthConfig::Bearer { token, .. } => token.is_some(),
            AuthConfig::Users { users } => users.iter().any(|user| user.token.is_some()),
        }
    }
}

/// The identity a single `type = "bearer"` entry authenticates as: its `name`, or `"bearer"`
/// when omitted (the identity existing configs have always produced).
fn bearer_identity(name: Option<&str>) -> Result<String> {
    let identity = name.unwrap_or("bearer");
    validate_identity(identity).map_err(|error| anyhow!("auth: name: {error}"))?;
    Ok(identity.to_string())
}

/// Reads exactly one source so a stale inline token cannot override its replacement.
/// `label` identifies the affected auth table without exposing its secret.
fn resolve_secret(
    token: Option<&Secret>,
    token_env: Option<&str>,
    token_file: Option<&Path>,
    label: &str,
) -> Result<Secret> {
    let secret = match (token, token_env, token_file) {
        (Some(token), None, None) => token.clone(),
        (None, Some(name), None) => std::env::var(name)
            .map_err(|_| anyhow!("{label}: environment variable '{name}' is unset or isn't UTF-8"))?
            .into(),
        (None, None, Some(path)) => nimbus_vault::fsutil::read_token_file(path)
            .map(Secret::from)
            .with_context(|| format!("{label}: reading bearer token file {}", path.display()))?,
        (None, None, None) => {
            return Err(anyhow!(
                "{label}: set one of token, token_env or token_file"
            ));
        }
        _ => {
            return Err(anyhow!(
                "{label}: set only one of token, token_env or token_file"
            ));
        }
    };
    if secret.is_empty() {
        return Err(anyhow!("{label}: the configured token is empty"));
    }
    Ok(secret)
}

/// One resolved named token: the identity it authenticates and its secret.
#[derive(Debug, Clone)]
pub struct NamedToken {
    pub name: String,
    pub token: Secret,
}

/// Refuses two different names sharing one credential: [`Auth::authenticate`] scans every
/// entry, so duplicates would silently resolve a token to whichever name was listed last
/// (wrong grants after a copy/paste or rotation mistake). The error names only the users, never
/// the shared token.
fn refuse_duplicate_tokens(users: &[NamedToken]) -> Result<()> {
    for (index, first) in users.iter().enumerate() {
        for second in &users[index + 1..] {
            if first.token.matches(second.token.expose().as_bytes()) {
                return Err(anyhow!(
                    "auth: users '{}' and '{}' share the same token; each user needs a distinct token",
                    first.name,
                    second.name
                ));
            }
        }
    }
    Ok(())
}

/// The authentication the running server enforces: an [`AuthConfig`] with its secret read.
#[derive(Debug, Clone, Default)]
pub enum Auth {
    /// Every request is served as the anonymous identity.
    #[default]
    None,
    /// Requests must carry `Authorization: Bearer <token>`, authenticating as `"bearer"`.
    Bearer { token: Secret },
    /// Requests must carry one of the configured named bearer tokens; each authenticates as its
    /// own identity. All secrets are compared (without short-circuiting) so a wrong token does
    /// not reveal which entry it almost matched.
    Named { users: Vec<NamedToken> },
}

impl Auth {
    pub fn authenticate(&self, headers: &HeaderMap) -> Result<Identity, AuthError> {
        match self {
            Auth::None => Ok(Identity::anonymous()),
            Auth::Bearer { token } => {
                let presented = bearer_token(headers).ok_or(AuthError::Missing)?;
                if token.matches(presented.as_bytes()) {
                    Ok(Identity::new("bearer"))
                } else {
                    Err(AuthError::Invalid)
                }
            }
            Auth::Named { users } => {
                let presented = bearer_token(headers).ok_or(AuthError::Missing)?;
                let mut matched = None;
                for user in users {
                    if user.token.matches(presented.as_bytes()) {
                        matched = Some(user.name.clone());
                    }
                }
                match matched {
                    Some(name) => Ok(Identity::new(name)),
                    None => Err(AuthError::Invalid),
                }
            }
        }
    }

    /// The identities this server can authenticate. `anonymous` for [`Auth::None`], `bearer`
    /// for a legacy single token, else the configured names. `[access]` keys are matched against
    /// this set exactly (case-sensitively); config resolution has already refused two configured
    /// names that differ only in case.
    pub fn known_identities(&self) -> HashSet<String> {
        match self {
            Auth::None => HashSet::from([String::from("anonymous")]),
            Auth::Bearer { .. } => HashSet::from([String::from("bearer")]),
            Auth::Named { users } => users.iter().map(|user| user.name.clone()).collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub name: String,
}

impl Identity {
    pub fn new(name: impl Into<String>) -> Self {
        Identity { name: name.into() }
    }
    pub fn anonymous() -> Self {
        Identity::new("anonymous")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthError {
    Missing,
    Invalid,
}

impl IntoResponse for AuthError {
    fn into_response(self) -> Response {
        let message = match self {
            AuthError::Missing => "missing credentials",
            AuthError::Invalid => "invalid credentials",
        };
        (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            ErrorBody::json(message),
        )
            .into_response()
    }
}

pub async fn authenticate(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Result<Response, AuthError> {
    let identity = state.auth.authenticate(request.headers())?;
    request.extensions_mut().insert(identity);
    Ok(next.run(request).await)
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme
        .eq_ignore_ascii_case("bearer")
        .then(|| token.trim_start())
}

#[cfg(test)]
#[path = "tests/auth.rs"]
mod tests;
