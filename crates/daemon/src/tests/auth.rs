use super::*;
use crate::config::FileConfig;
use axum::http::HeaderValue;

fn headers(authorization: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_str(authorization).unwrap(),
    );
    headers
}

#[test]
fn no_auth_configured_lets_everything_through_as_anonymous() {
    let identity = Auth::None.authenticate(&HeaderMap::new()).unwrap();
    assert_eq!(identity, Identity::anonymous());
}

#[test]
fn bearer_accepts_the_configured_token() {
    let auth = Auth::Bearer {
        token: "s3cr3t".into(),
    };
    assert!(auth.authenticate(&headers("Bearer s3cr3t")).is_ok());
}

#[test]
fn the_bearer_scheme_is_matched_case_insensitively() {
    let auth = Auth::Bearer {
        token: "s3cr3t".into(),
    };
    assert!(auth.authenticate(&headers("bearer s3cr3t")).is_ok());
    assert!(auth.authenticate(&headers("BEARER s3cr3t")).is_ok());
}

#[test]
fn bearer_rejects_a_wrong_token() {
    let auth = Auth::Bearer {
        token: "s3cr3t".into(),
    };
    assert_eq!(
        auth.authenticate(&headers("Bearer nope")),
        Err(AuthError::Invalid)
    );
}

#[test]
fn bearer_rejects_a_prefix_of_the_token() {
    let auth = Auth::Bearer {
        token: "s3cr3t".into(),
    };
    assert_eq!(
        auth.authenticate(&headers("Bearer s3cr")),
        Err(AuthError::Invalid)
    );
}

#[test]
fn bearer_rejects_a_missing_header() {
    let auth = Auth::Bearer {
        token: "s3cr3t".into(),
    };
    assert_eq!(
        auth.authenticate(&HeaderMap::new()),
        Err(AuthError::Missing)
    );
}

#[test]
fn bearer_rejects_another_scheme() {
    let auth = Auth::Bearer {
        token: "s3cr3t".into(),
    };
    assert_eq!(
        auth.authenticate(&headers("Basic s3cr3t")),
        Err(AuthError::Missing)
    );
}

#[test]
fn only_the_none_scheme_counts_as_open() {
    assert!(AuthConfig::None.is_open());
    assert!(
        !AuthConfig::Bearer {
            name: None,
            token: Some("s3cr3t".into()),
            token_file: None,
            token_env: None,
        }
        .is_open()
    );
}

// --- Resolving the [auth] table ---

fn bearer_config(token: Option<&str>, token_file: Option<PathBuf>) -> AuthConfig {
    AuthConfig::Bearer {
        name: None,
        token: token.map(Secret::from),
        token_file,
        token_env: None,
    }
}

/// A `token_file` config pointing at a file in `dir` that holds `contents`.
fn token_file_config(dir: &Path, contents: &str) -> AuthConfig {
    let path = dir.join("token");
    nimbus_vault::fsutil::atomic_write(&path, contents.as_bytes(), Some(0o600)).unwrap();
    bearer_config(None, Some(path))
}

/// The error `config.resolve()` gives, with its context chain.
fn resolve_error(config: &AuthConfig) -> String {
    match config.resolve() {
        Ok(auth) => panic!("{config:?} should have been refused, got {auth:?}"),
        Err(e) => format!("{e:#}"),
    }
}

fn token_of(auth: Auth) -> String {
    match auth {
        Auth::Bearer { token } => token.expose().to_string(),
        other => panic!("expected a bearer token, got {other:?}"),
    }
}

#[test]
fn resolve_reads_the_token_from_token_file() {
    let dir = tempfile::tempdir().unwrap();
    let config = token_file_config(dir.path(), "s3cr3t");
    assert_eq!(token_of(config.resolve().unwrap()), "s3cr3t");
}

#[cfg(unix)]
#[test]
fn resolve_refuses_a_token_file_readable_by_other_users() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir().unwrap();
    let config = token_file_config(dir.path(), "s3cr3t");
    let path = dir.path().join("token");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
    let error = resolve_error(&config);
    assert!(error.contains(&path.display().to_string()), "{error}");
    assert!(error.contains("chmod 600"), "{error}");
    assert!(!error.contains("s3cr3t"), "{error}");
}

#[test]
fn token_env_resolves_for_both_bearer_and_named_users() {
    let expected = std::env::var("PATH").unwrap();
    let bearer: AuthConfig = toml::from_str("type = 'bearer'\ntoken_env = 'PATH'").unwrap();
    assert_eq!(token_of(bearer.resolve().unwrap()), expected);
    let users: AuthConfig =
        toml::from_str("type = 'users'\n[[users]]\nname = 'alice'\ntoken_env = 'PATH'").unwrap();
    let Auth::Named { users } = users.resolve().unwrap() else {
        panic!("expected named authentication");
    };
    assert_eq!(users[0].name, "alice");
    assert!(users[0].token.matches(expected.as_bytes()));
}

#[test]
fn token_env_is_required_when_configured_and_cannot_be_combined_with_another_source() {
    let config = "type = 'bearer'\ntoken_env = 'NIMBUS_TEST_UNSET_DAEMON_TOKEN'";
    let missing: AuthConfig = toml::from_str(config).unwrap();
    assert!(resolve_error(&missing).contains("NIMBUS_TEST_UNSET_DAEMON_TOKEN"));
    let multiple: AuthConfig = toml::from_str(&format!("{config}\ntoken = 'inline'")).unwrap();
    assert!(resolve_error(&multiple).contains("set only one of"));
}

#[test]
fn resolve_drops_the_newline_a_token_file_ends_with() {
    let dir = tempfile::tempdir().unwrap();
    let config = token_file_config(dir.path(), "s3cr3t\n");
    assert_eq!(token_of(config.resolve().unwrap()), "s3cr3t");
}

#[test]
fn resolve_refuses_both_token_and_token_file() {
    let config = bearer_config(Some("s3cr3t"), Some(PathBuf::from("/etc/nimbus/token")));
    let error = resolve_error(&config);
    assert!(
        error.contains("set only one of token, token_env or token_file"),
        "{error}"
    );
}

#[test]
fn resolve_refuses_a_bearer_table_with_neither() {
    let error = resolve_error(&bearer_config(None, None));
    assert!(
        error.contains("set one of token, token_env or token_file"),
        "{error}"
    );
}

#[test]
fn resolve_names_a_missing_token_file() {
    let error = resolve_error(&bearer_config(
        None,
        Some(PathBuf::from("/nonexistent/token")),
    ));
    assert!(error.contains("/nonexistent/token"), "{error}");
}

#[test]
fn resolve_refuses_an_empty_token_file() {
    let dir = tempfile::tempdir().unwrap();
    let error = resolve_error(&token_file_config(dir.path(), "\n"));
    let path = dir.path().join("token").display().to_string();
    assert!(error.contains(&path), "{error}");
    assert!(error.contains("empty"), "{error}");
}

#[test]
fn resolve_refuses_an_empty_inline_token() {
    let error = resolve_error(&bearer_config(Some(""), None));
    assert!(error.contains("the configured token is empty"), "{error}");
}

#[test]
fn a_token_read_from_a_file_authenticates_requests() {
    let dir = tempfile::tempdir().unwrap();
    let auth = token_file_config(dir.path(), "s3cr3t\n").resolve().unwrap();
    assert!(auth.authenticate(&headers("Bearer s3cr3t")).is_ok());
    assert_eq!(
        auth.authenticate(&headers("Bearer nope")),
        Err(AuthError::Invalid)
    );
}

#[test]
fn debug_output_never_shows_the_token() {
    let auth = Auth::Bearer {
        token: "s3cr3t".into(),
    };
    let debug = format!("{auth:?}");
    assert!(!debug.contains("s3cr3t"), "{debug}");
    assert!(debug.contains("redacted"), "{debug}");
}

// --- named identities ---

fn users_config(users: Vec<(&str, Option<&str>, Option<PathBuf>)>) -> AuthConfig {
    AuthConfig::Users {
        users: users
            .into_iter()
            .map(|(name, token, token_file)| UserTokenConfig {
                name: name.to_string(),
                token: token.map(Secret::from),
                token_file,
                token_env: None,
            })
            .collect(),
    }
}

#[test]
fn a_single_bearer_defaults_to_the_bearer_identity() {
    let auth = bearer_config(Some("s3cr3t"), None).resolve().unwrap();
    assert_eq!(
        auth.authenticate(&headers("Bearer s3cr3t")).unwrap(),
        Identity::new("bearer")
    );
}

#[test]
fn a_named_bearer_authenticates_as_its_name() {
    let config = AuthConfig::Bearer {
        name: Some("alice".to_string()),
        token: Some("s3cr3t".into()),
        token_file: None,
        token_env: None,
    };
    let auth = config.resolve().unwrap();
    assert_eq!(
        auth.authenticate(&headers("Bearer s3cr3t")).unwrap(),
        Identity::new("alice")
    );
    assert_eq!(
        auth.known_identities(),
        HashSet::from(["alice".to_string()])
    );
}

#[test]
fn multiple_named_users_each_authenticate_as_their_own_identity() {
    let auth = users_config(vec![
        ("alice", Some("a-secret"), None),
        ("bob", Some("b-secret"), None),
    ])
    .resolve()
    .unwrap();

    assert_eq!(
        auth.authenticate(&headers("Bearer a-secret")).unwrap(),
        Identity::new("alice")
    );
    assert_eq!(
        auth.authenticate(&headers("Bearer b-secret")).unwrap(),
        Identity::new("bob")
    );
    assert_eq!(
        auth.authenticate(&headers("Bearer nope")),
        Err(AuthError::Invalid)
    );
    assert_eq!(
        auth.authenticate(&headers("Bearer a-secre")),
        Err(AuthError::Invalid)
    );
    assert_eq!(
        auth.authenticate(&HeaderMap::new()),
        Err(AuthError::Missing)
    );
}

#[test]
fn duplicate_tokens_for_different_users_are_refused_without_exposing_the_secret() {
    let duplicate = users_config(vec![
        ("alice", Some("shared-secret-value"), None),
        ("bob", Some("shared-secret-value"), None),
    ]);
    let error = resolve_error(&duplicate);
    assert!(error.contains("share the same token"), "{error}");
    assert!(error.contains("alice") && error.contains("bob"), "{error}");
    assert!(!error.contains("shared-secret-value"), "{error}");

    // The same collision through a token file and an inline token is also caught after both
    // sources are resolved.
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    nimbus_vault::fsutil::atomic_write(&token, b"file-secret\n", Some(0o600)).unwrap();
    let duplicate = users_config(vec![
        ("alice", None, Some(token)),
        ("bob", Some("file-secret"), None),
    ]);
    let error = resolve_error(&duplicate);
    assert!(error.contains("share the same token"), "{error}");
    assert!(!error.contains("file-secret"), "{error}");
}

#[test]
fn named_users_read_their_tokens_from_files() {
    let dir = tempfile::tempdir().unwrap();
    let alice_token = dir.path().join("alice.token");
    nimbus_vault::fsutil::atomic_write(&alice_token, b"alice-secret\n", Some(0o600)).unwrap();
    let config = users_config(vec![
        ("alice", None, Some(alice_token)),
        ("bob", Some("bob-secret"), None),
    ]);
    let auth = config.resolve().unwrap();
    assert_eq!(
        auth.authenticate(&headers("Bearer alice-secret")).unwrap(),
        Identity::new("alice")
    );
    assert_eq!(
        auth.authenticate(&headers("Bearer bob-secret")).unwrap(),
        Identity::new("bob")
    );
}

#[test]
fn named_users_refuse_duplicate_or_unsafe_identity_names() {
    let duplicate = users_config(vec![
        ("alice", Some("one"), None),
        ("alice", Some("two"), None),
    ]);
    let error = resolve_error(&duplicate);
    assert!(error.contains("two users are named 'alice'"), "{error}");

    for bad in ["../alice", "alice/bob", "ali ce", ""] {
        let config = users_config(vec![(bad, Some("s3cr3t"), None)]);
        assert!(config.resolve().is_err(), "{bad:?} should be refused");
        assert!(
            config.known_identities().is_err(),
            "{bad:?} should be refused"
        );
    }
}

#[test]
fn case_differing_user_names_are_refused() {
    let duplicate = users_config(vec![
        ("Alice", Some("one"), None),
        ("alice", Some("two"), None),
    ]);
    let error = resolve_error(&duplicate);
    assert!(error.contains("differ only in case"), "{error}");
    assert!(
        error.contains("Alice") && error.contains("alice"),
        "{error}"
    );
    assert!(
        duplicate.known_identities().is_err(),
        "known_identities must apply the same rule"
    );
}

#[test]
fn a_user_must_have_exactly_one_nonempty_token_source() {
    let none = users_config(vec![("alice", None, None)]);
    assert!(resolve_error(&none).contains("set one of token, token_env or token_file"));
    let both = users_config(vec![(
        "alice",
        Some("s3cr3t"),
        Some(PathBuf::from("/etc/nimbus/token")),
    )]);
    assert!(resolve_error(&both).contains("set only one of token, token_env or token_file"));
    let empty = users_config(vec![("alice", Some(""), None)]);
    assert!(resolve_error(&empty).contains("the configured token is empty"));
    let no_users = users_config(Vec::new());
    assert!(resolve_error(&no_users).contains("at least one"));
}

#[test]
fn named_auth_keeps_tokens_out_of_debug_output() {
    let auth = users_config(vec![("alice", Some("alice-secret"), None)])
        .resolve()
        .unwrap();
    let debug = format!("{auth:?}");
    assert!(!debug.contains("alice-secret"), "{debug}");
    assert!(debug.contains("redacted"), "{debug}");
}

#[test]
fn known_identities_lists_every_configured_identity() {
    assert_eq!(
        AuthConfig::None.known_identities().unwrap(),
        HashSet::from(["anonymous".to_string()])
    );
    assert_eq!(
        bearer_config(Some("s3cr3t"), None)
            .known_identities()
            .unwrap(),
        HashSet::from(["bearer".to_string()])
    );
    assert_eq!(
        users_config(vec![("alice", Some("a"), None), ("bob", Some("b"), None)])
            .known_identities()
            .unwrap(),
        HashSet::from(["alice".to_string(), "bob".to_string()])
    );
}

#[test]
fn the_users_table_is_a_closed_config_shape() {
    let raw = r#"
        [auth]
        type = "users"
        [[auth.users]]
        name = "alice"
        token = "s3cr3t"
        extra = "typo"
    "#;
    assert!(toml::from_str::<FileConfig>(raw).is_err());
}

#[test]
fn inline_user_tokens_make_the_config_file_private() {
    let inline = users_config(vec![("alice", Some("s3cr3t"), None)]);
    assert!(inline.holds_secret());
    assert!(!inline.is_open());
    let file_only = users_config(vec![(
        "alice",
        None,
        Some(PathBuf::from("/etc/nimbus/token")),
    )]);
    assert!(!file_only.holds_secret());
    assert!(!file_only.is_open());
}
