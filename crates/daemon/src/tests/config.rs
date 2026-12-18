use super::*;
use crate::auth::AuthConfig;

fn args() -> Args {
    Args::default()
}

fn config_path() -> PathBuf {
    PathBuf::from("/nonexistent/daemon_config.toml")
}

#[test]
fn flags_win_over_the_file() {
    let file = FileConfig {
        vaults_path: Some(PathBuf::from("/from/file")),
        bind: Some("127.0.0.1:1111".parse().unwrap()),
        read_only: Some(false),
        auth: None,
        ..FileConfig::default()
    };
    let args = Args {
        vaults: Some(PathBuf::from("/from/flag")),
        bind: Some("127.0.0.1:2222".parse().unwrap()),
        ..args()
    };

    let config = Config::merge(file, &args, &config_path()).unwrap();

    assert_eq!(config.vaults_path, PathBuf::from("/from/flag"));
    assert_eq!(config.bind, "127.0.0.1:2222".parse().unwrap());
}

#[test]
fn the_file_wins_over_the_defaults() {
    let file = FileConfig {
        vaults_path: Some(PathBuf::from("/vaults")),
        bind: Some("0.0.0.0:9000".parse().unwrap()),
        ..FileConfig::default()
    };

    let config = Config::merge(file, &args(), &config_path()).unwrap();

    assert_eq!(config.bind, "0.0.0.0:9000".parse().unwrap());
}

#[test]
fn the_default_bind_is_loopback() {
    let file = FileConfig {
        vaults_path: Some(PathBuf::from("/vaults")),
        ..FileConfig::default()
    };

    let config = Config::merge(file, &args(), &config_path()).unwrap();

    assert_eq!(config.bind, DEFAULT_BIND.parse().unwrap());
    assert!(config.bind.ip().is_loopback());
}

#[test]
fn a_missing_vaults_path_names_the_config_file_to_edit() {
    let error = Config::merge(FileConfig::default(), &args(), &config_path()).unwrap_err();

    let message = error.to_string();
    assert!(
        message.contains("/nonexistent/daemon_config.toml"),
        "{message}"
    );
    assert!(message.contains("--vaults"), "{message}");
}

#[test]
fn read_only_is_a_one_way_switch() {
    let locked = FileConfig {
        vaults_path: Some(PathBuf::from("/vaults")),
        read_only: Some(true),
        ..FileConfig::default()
    };
    assert!(
        Config::merge(locked, &args(), &config_path())
            .unwrap()
            .read_only
    );

    let open = FileConfig {
        vaults_path: Some(PathBuf::from("/vaults")),
        read_only: Some(false),
        ..FileConfig::default()
    };
    let args = Args {
        read_only: true,
        ..args()
    };
    assert!(
        Config::merge(open, &args, &config_path())
            .unwrap()
            .read_only
    );
}

#[test]
fn the_token_flag_replaces_the_configured_auth() {
    let file = FileConfig {
        vaults_path: Some(PathBuf::from("/vaults")),
        auth: Some(AuthConfig::None),
        ..FileConfig::default()
    };
    let args = Args {
        token: Some("from-flag".into()),
        ..args()
    };

    let config = Config::merge(file, &args, &config_path()).unwrap();

    match config.auth {
        AuthConfig::Bearer {
            token, token_file, ..
        } => {
            assert_eq!(token.as_ref().map(Secret::expose), Some("from-flag"));
            assert_eq!(token_file, None);
        }
        other => panic!("expected a bearer token, got {other:?}"),
    }
}

#[test]
fn auth_defaults_to_none_when_the_file_omits_it() {
    let file = FileConfig {
        vaults_path: Some(PathBuf::from("/vaults")),
        ..FileConfig::default()
    };

    let config = Config::merge(file, &args(), &config_path()).unwrap();

    assert!(config.auth.is_open());
}

#[test]
fn a_full_config_file_parses() {
    let raw = r#"
        vaults_path = "/srv/nimbus/vaults"
        bind = "0.0.0.0:8080"
        read_only = true

        [auth]
        type = "bearer"
        token = "s3cr3t"
    "#;

    let file: FileConfig = toml::from_str(raw).unwrap();

    assert_eq!(file.vaults_path, Some(PathBuf::from("/srv/nimbus/vaults")));
    assert_eq!(file.read_only, Some(true));
    match file.auth.unwrap() {
        AuthConfig::Bearer { token, .. } => {
            assert_eq!(token.as_ref().map(Secret::expose), Some("s3cr3t"))
        }
        other => panic!("expected a bearer token, got {other:?}"),
    }
}

#[test]
fn a_config_file_with_only_a_vaults_path_parses() {
    let file: FileConfig = toml::from_str(r#"vaults_path = "/srv/vaults""#).unwrap();
    assert_eq!(file.vaults_path, Some(PathBuf::from("/srv/vaults")));
    assert!(file.auth.is_none());
}

#[test]
fn a_misspelled_key_is_an_error_rather_than_silently_ignored() {
    let result: Result<FileConfig, _> = toml::from_str(r#"vaults_paths = "/srv/vaults""#);
    assert!(result.is_err());
}

#[test]
fn an_explicit_config_that_does_not_exist_is_an_error() {
    let args = Args {
        config: Some(PathBuf::from("/nonexistent/nimbus-daemon.toml")),
        vaults: Some(PathBuf::from("/vaults")),
        ..args()
    };

    let error = Config::resolve(&args).unwrap_err();

    assert!(error.to_string().contains("no config file at"), "{error}");
}

#[test]
fn the_config_written_on_first_run_parses_back_into_the_built_in_defaults() {
    let raw = toml::to_string_pretty(&FileConfig::initial()).unwrap();

    let file: FileConfig = toml::from_str(&raw).unwrap();
    let config = Config::merge(file, &args(), &config_path()).unwrap();

    assert_eq!(config.bind, DEFAULT_BIND.parse().unwrap());
    assert!(!config.read_only);
    assert!(config.auth.is_open());
    assert_eq!(
        config.vaults_path,
        nimbus_vault::config::VaultConfig::default_dir()
    );
}

#[test]
fn writing_the_default_config_creates_the_directories_it_needs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested/daemon_config.toml");
    let vaults = dir.path().join("nested/vaults");

    let file = FileConfig {
        vaults_path: Some(vaults.clone()),
        ..FileConfig::initial()
    };
    file.write(&path).unwrap();

    assert!(path.is_file());
    assert!(vaults.is_dir());

    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(raw.starts_with('#'), "{raw}");
    let parsed: FileConfig = toml::from_str(&raw).unwrap();
    assert_eq!(parsed.vaults_path, Some(vaults));
}

#[test]
fn an_existing_config_file_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("daemon_config.toml");
    let original = "vaults_path = \"/from/file\"\n";
    std::fs::write(&path, original).unwrap();

    let args = Args {
        config: Some(path.clone()),
        ..args()
    };
    Config::resolve(&args).unwrap();

    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
}

#[test]
fn resolve_reads_the_file_and_then_applies_the_flags() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("daemon_config.toml");
    let vaults = std::path::absolute("/from/file").unwrap();
    std::fs::write(
        &path,
        format!(
            "vaults_path = '{}'\nbind = \"127.0.0.1:1111\"\n",
            vaults.display()
        ),
    )
    .unwrap();

    let args = Args {
        config: Some(path),
        bind: Some("127.0.0.1:2222".parse().unwrap()),
        ..args()
    };

    let config = Config::resolve(&args).unwrap();

    assert_eq!(config.vaults_path, vaults);
    assert_eq!(config.bind, "127.0.0.1:2222".parse().unwrap());
}

// --- regressions: the generated config is written atomically, and kept private with a token ---

#[test]
fn the_generated_default_config_is_written_whole_and_parses_back() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested/daemon_config.toml");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    // A stale, longer file in the way must be replaced completely, not partially overwritten.
    std::fs::write(&path, "x".repeat(4096)).unwrap();
    let mut initial = FileConfig::initial();
    initial.vaults_path = Some(dir.path().join("vaults"));

    initial.write(&path).unwrap();
    let raw = std::fs::read_to_string(&path).unwrap();
    let parsed: FileConfig = toml::from_str(&raw).unwrap();
    assert_eq!(parsed.vaults_path, Some(dir.path().join("vaults")));
    assert!(!raw.contains("xxxx"));
    // No temp file left next to it.
    assert_eq!(
        std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
        1
    );
}

#[cfg(unix)]
#[test]
fn a_config_holding_a_bearer_token_is_written_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let mode_of = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;

    let mut with_token = FileConfig::initial();
    with_token.vaults_path = Some(dir.path().join("vaults"));
    with_token.auth = Some(bearer());
    let secret = dir.path().join("secret.toml");
    with_token.write(&secret).unwrap();
    assert_eq!(mode_of(&secret), 0o600);

    let mut open = FileConfig::initial();
    open.vaults_path = Some(dir.path().join("vaults"));
    let plain = dir.path().join("plain.toml");
    open.write(&plain).unwrap();
    assert_ne!(mode_of(&plain), 0o600);
}

// --- TLS settings and the plain-HTTP safety rule ---

/// A resolved config with `bind` and `auth`, and everything TLS-related off.
fn config_with(bind: &str, auth: AuthConfig) -> Config {
    Config {
        vaults_path: PathBuf::from("/vaults"),
        bind: bind.parse().unwrap(),
        read_only: false,
        auth,
        tls: None,
        allow_insecure_http: false,
        access: None,
        jobs: Vec::new(),
    }
}

fn bearer() -> AuthConfig {
    AuthConfig::Bearer {
        name: None,
        token: Some("s3cr3t".into()),
        token_file: None,
        token_env: None,
    }
}

fn bearer_from_file() -> AuthConfig {
    AuthConfig::Bearer {
        name: None,
        token: None,
        token_file: Some(PathBuf::from("/etc/nimbus/token")),
        token_env: None,
    }
}

fn some_tls() -> TlsConfig {
    TlsConfig {
        cert_file: std::path::absolute("/etc/nimbus/cert.pem").unwrap(),
        key_file: std::path::absolute("/etc/nimbus/key.pem").unwrap(),
    }
}

#[test]
fn validate_refuses_a_bearer_token_over_plain_http_on_a_reachable_address() {
    for bind in ["192.168.1.10:8080", "0.0.0.0:8080", "[::]:8080"] {
        let error = config_with(bind, bearer()).validate().unwrap_err();
        assert!(error.to_string().contains("plain HTTP"), "{bind}: {error}");
    }
}

#[test]
fn validate_allows_it_with_allow_insecure_http_but_warns() {
    let mut config = config_with("0.0.0.0:8080", bearer());
    config.allow_insecure_http = true;
    let warnings = config.validate().unwrap();
    assert!(
        warnings.iter().any(|w| w.contains("allow_insecure_http")),
        "{warnings:?}"
    );
}

#[test]
fn validate_accepts_loopback_or_tls_without_warnings() {
    for bind in ["127.0.0.1:8080", "[::1]:8080"] {
        assert_eq!(
            config_with(bind, bearer()).validate().unwrap(),
            Vec::<String>::new()
        );
    }
    let mut with_tls = config_with("0.0.0.0:8443", bearer());
    with_tls.tls = Some(some_tls());
    assert_eq!(with_tls.validate().unwrap(), Vec::<String>::new());
}

#[test]
fn validate_only_warns_about_no_auth_on_a_reachable_address() {
    let warnings = config_with("0.0.0.0:8080", AuthConfig::None)
        .validate()
        .unwrap();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("no authentication"), "{warnings:?}");
    assert!(
        config_with("127.0.0.1:8080", AuthConfig::None)
            .validate()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn the_tls_table_round_trips_through_the_config_file() {
    let file = FileConfig {
        vaults_path: Some(PathBuf::from("/vaults")),
        allow_insecure_http: Some(true),
        access: None,
        tls: Some(some_tls()),
        ..FileConfig::default()
    };
    let written = toml::to_string_pretty(&file).unwrap();
    assert!(written.contains("[tls]"), "{written}");
    let read_back: FileConfig = toml::from_str(&written).unwrap();
    assert_eq!(read_back.tls, Some(some_tls()));
    assert_eq!(read_back.allow_insecure_http, Some(true));
}

#[test]
fn the_generated_default_config_has_no_tls_settings() {
    let written = toml::to_string_pretty(&FileConfig::initial()).unwrap();
    assert!(!written.contains("tls"), "{written}");
    assert!(!written.contains("allow_insecure_http"), "{written}");
}

#[test]
fn an_unknown_key_in_the_tls_table_is_an_error() {
    let raw = "vaults_path = \"/vaults\"\n\n[tls]\ncert_file = \"c.pem\"\nkey_file = \"k.pem\"\nskip_verify = true\n";
    assert!(toml::from_str::<FileConfig>(raw).is_err());
}

#[test]
fn tls_cert_without_tls_key_is_an_error() {
    // Rejected by clap on the command line...
    assert!(Args::try_parse_from(["nimbus-daemon", "--tls-cert", "c.pem"]).is_err());
    assert!(Args::try_parse_from(["nimbus-daemon", "--tls-key", "k.pem"]).is_err());
    // ...and by merge for an `Args` built any other way.
    let args = Args {
        tls_cert: Some(PathBuf::from("c.pem")),
        ..Args::default()
    };
    let file = FileConfig {
        vaults_path: Some(PathBuf::from("/vaults")),
        ..FileConfig::default()
    };
    assert!(Config::merge(file, &args, &config_path()).is_err());
}

#[test]
fn tls_flags_win_over_the_tls_table() {
    let config_path = std::path::absolute("/nonexistent/daemon_config.toml").unwrap();
    let vaults = std::path::absolute("/vaults").unwrap();
    let parsed = Args::try_parse_from([
        "nimbus-daemon",
        "--tls-cert",
        "flag.pem",
        "--tls-key",
        "flag.key",
    ])
    .unwrap();
    let file = FileConfig {
        vaults_path: Some(vaults.clone()),
        tls: Some(some_tls()),
        ..FileConfig::default()
    };
    let config = Config::merge(file, &parsed, &config_path).unwrap();
    assert_eq!(
        config.tls,
        Some(TlsConfig {
            cert_file: PathBuf::from("flag.pem"),
            key_file: PathBuf::from("flag.key"),
        })
    );

    let from_file = FileConfig {
        vaults_path: Some(vaults),
        tls: Some(some_tls()),
        ..FileConfig::default()
    };
    let config = Config::merge(from_file, &args(), &config_path).unwrap();
    assert_eq!(config.tls, Some(some_tls()));
}

#[test]
fn allow_insecure_http_comes_only_from_the_file() {
    let file = FileConfig {
        vaults_path: Some(PathBuf::from("/vaults")),
        allow_insecure_http: Some(true),
        access: None,
        ..FileConfig::default()
    };
    assert!(
        Config::merge(file, &args(), &config_path())
            .unwrap()
            .allow_insecure_http
    );
    assert!(Args::try_parse_from(["nimbus-daemon", "--allow-insecure-http"]).is_err());
}

// --- token_file ---

#[test]
fn the_auth_table_accepts_token_file() {
    let raw = r#"
        [auth]
        type = "bearer"
        token_file = "/etc/nimbus/token"
    "#;

    let file: FileConfig = toml::from_str(raw).unwrap();

    match file.auth.unwrap() {
        AuthConfig::Bearer {
            token, token_file, ..
        } => {
            assert_eq!(token.as_ref().map(Secret::expose), None);
            assert_eq!(token_file, Some(PathBuf::from("/etc/nimbus/token")));
        }
        other => panic!("expected a bearer token file, got {other:?}"),
    }
}

#[test]
fn token_flag_replaces_a_token_file_from_the_file() {
    let file = FileConfig {
        vaults_path: Some(PathBuf::from("/vaults")),
        auth: Some(bearer_from_file()),
        ..FileConfig::default()
    };
    let args = Args {
        token: Some("from-flag".into()),
        ..args()
    };

    let config = Config::merge(file, &args, &config_path()).unwrap();

    match config.auth {
        AuthConfig::Bearer {
            token, token_file, ..
        } => {
            assert_eq!(token.as_ref().map(Secret::expose), Some("from-flag"));
            assert_eq!(token_file, None);
        }
        other => panic!("expected a bearer token, got {other:?}"),
    }
}

#[test]
fn validate_refuses_a_token_file_over_plain_http_on_a_reachable_address() {
    let error = config_with("0.0.0.0:8080", bearer_from_file())
        .validate()
        .unwrap_err();
    assert!(error.to_string().contains("plain HTTP"), "{error}");
}

#[cfg(unix)]
#[test]
fn a_config_with_only_a_token_file_is_not_made_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let mut config = FileConfig::initial();
    config.vaults_path = Some(dir.path().join("vaults"));
    config.auth = Some(bearer_from_file());
    assert!(!bearer_from_file().holds_secret());

    let path = dir.path().join("daemon_config.toml");
    config.write(&path).unwrap();

    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_ne!(mode, 0o600);
}

// --- secrets stay out of Debug ---

#[test]
fn no_debug_view_shows_the_token() {
    let args = Args::try_parse_from(["nimbus-daemon", "--token", "s3cr3t"]).unwrap();
    let file = FileConfig {
        vaults_path: Some(PathBuf::from("/vaults")),
        auth: Some(bearer()),
        ..FileConfig::default()
    };
    let file_view = format!("{file:?}");
    let config = Config::merge(file, &args, &config_path()).unwrap();
    let views = [
        format!("{:?}", bearer()),
        format!("{:?}", bearer().resolve().unwrap()),
        file_view,
        format!("{args:?}"),
        format!("{config:?}"),
    ];

    for view in views {
        assert!(!view.contains("s3cr3t"), "{view}");
    }
}

#[test]
fn relative_paths_in_the_file_resolve_against_its_directory() {
    let file = FileConfig {
        vaults_path: Some(PathBuf::from("vaults")),
        auth: Some(AuthConfig::Bearer {
            name: None,
            token: None,
            token_file: Some(PathBuf::from("secrets/token")),
            token_env: None,
        }),
        tls: Some(TlsConfig {
            cert_file: PathBuf::from("tls/cert.pem"),
            key_file: PathBuf::from("../keys/key.pem"),
        }),
        ..FileConfig::default()
    };
    let config_path = std::path::absolute("/etc/nimbus/daemon_config.toml").unwrap();
    let config_dir = config_path.parent().unwrap();
    let config = Config::merge(file, &args(), &config_path).unwrap();

    assert_eq!(
        config.vaults_path,
        std::path::absolute("/etc/nimbus/vaults").unwrap()
    );
    assert_eq!(
        config.tls,
        Some(TlsConfig {
            cert_file: std::path::absolute("/etc/nimbus/tls/cert.pem").unwrap(),
            // resolve_against joins without normalizing, so keep the `..` component.
            key_file: config_dir.join("../keys/key.pem"),
        })
    );
    match config.auth {
        AuthConfig::Bearer { token_file, .. } => assert_eq!(
            token_file,
            Some(std::path::absolute("/etc/nimbus/secrets/token").unwrap())
        ),
        other => panic!("expected bearer auth, got {other:?}"),
    }
}

#[test]
fn absolute_paths_in_the_file_are_untouched() {
    let vaults = std::path::absolute("/srv/vaults").unwrap();
    let file = FileConfig {
        vaults_path: Some(vaults.clone()),
        tls: Some(some_tls()),
        ..FileConfig::default()
    };
    let config_path = std::path::absolute("/etc/nimbus/daemon_config.toml").unwrap();
    let config = Config::merge(file, &args(), &config_path).unwrap();
    assert_eq!(config.vaults_path, vaults);
    assert_eq!(config.tls, Some(some_tls()));
}

#[test]
fn path_flags_stay_relative_to_the_current_directory() {
    let parsed = Args::try_parse_from([
        "nimbus-daemon",
        "--vaults",
        "vaults",
        "--tls-cert",
        "cert.pem",
        "--tls-key",
        "key.pem",
    ])
    .unwrap();
    let config = Config::merge(
        FileConfig::default(),
        &parsed,
        Path::new("/etc/nimbus/daemon_config.toml"),
    )
    .unwrap();
    assert_eq!(config.vaults_path, PathBuf::from("vaults"));
    assert_eq!(
        config.tls,
        Some(TlsConfig {
            cert_file: PathBuf::from("cert.pem"),
            key_file: PathBuf::from("key.pem"),
        })
    );
}

#[test]
fn a_malformed_config_never_echoes_the_token() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("daemon_config.toml");
    for (line, secret) in [
        ("token = \"SUPERSECRET-123\" extra", "SUPERSECRET-123"),
        ("token = 12345678", "12345678"),
        ("token = [\"SUPERSECRET-456\"]", "SUPERSECRET-456"),
    ] {
        std::fs::write(
            &path,
            format!("vaults_path = \"/srv/vaults\"\n\n[auth]\ntype = \"bearer\"\n{line}\n"),
        )
        .unwrap();
        let args = Args {
            config: Some(path.clone()),
            ..Args::default()
        };
        let error = Config::resolve(&args).unwrap_err();
        for shown in [
            error.to_string(),
            format!("{error:?}"),
            format!("{error:#}"),
        ] {
            assert!(!shown.contains(secret), "{line:?} leaked: {shown}");
        }
        assert!(
            format!("{error:#}").contains("daemon_config.toml"),
            "{error:#}"
        );
    }
}

// --- [[jobs]] ---

fn sample_job(name: &str) -> JobConfig {
    JobConfig {
        name: name.to_string(),
        vault: "photos".to_string(),
        remote: PathBuf::from("/etc/nimbus/backup-origin.toml"),
        direction: "push".to_string(),
        schedule: "0 3 * * *".to_string(),
        force: false,
    }
}

fn config_with_jobs(jobs: Vec<JobConfig>) -> FileConfig {
    FileConfig {
        vaults_path: Some(PathBuf::from("/vaults")),
        jobs,
        ..FileConfig::default()
    }
}

#[test]
fn a_jobs_array_of_tables_parses_with_force_defaulting_to_false() {
    let raw = r#"
        vaults_path = "/srv/nimbus/vaults"

        [[jobs]]
        name = "nightly-photos"
        vault = "photos"
        remote = "/etc/nimbus/backup-origin.toml"
        direction = "push"
        schedule = "0 3 * * *"

        [[jobs]]
        name = "pull-docs"
        vault = "docs"
        remote = "remotes/docs.toml"
        direction = "pull"
        schedule = "*/15 * * * *"
        force = true
    "#;

    let file: FileConfig = toml::from_str(raw).unwrap();

    assert_eq!(file.jobs.len(), 2);
    let nightly = &file.jobs[0];
    assert_eq!(nightly.name, "nightly-photos");
    assert_eq!(nightly.vault, "photos");
    assert_eq!(
        nightly.remote,
        PathBuf::from("/etc/nimbus/backup-origin.toml")
    );
    assert_eq!(nightly.direction, "push");
    assert_eq!(nightly.schedule, "0 3 * * *");
    assert!(!nightly.force);

    let pull = &file.jobs[1];
    assert_eq!(pull.direction, "pull");
    assert_eq!(pull.schedule, "*/15 * * * *");
    assert!(pull.force);
}

#[test]
fn a_config_file_without_jobs_has_none() {
    let file: FileConfig = toml::from_str(r#"vaults_path = "/srv/vaults""#).unwrap();
    assert!(file.jobs.is_empty());
    assert!(FileConfig::initial().jobs.is_empty());

    let written = toml::to_string_pretty(&FileConfig::initial()).unwrap();
    assert!(!written.contains("jobs"), "{written}");
}

#[test]
fn an_unknown_key_in_a_job_is_rejected() {
    let raw = r#"
        vaults_path = "/srv/vaults"

        [[jobs]]
        name = "nightly"
        vault = "photos"
        remote = "/etc/nimbus/backup-origin.toml"
        direction = "push"
        schedule = "0 3 * * *"
        retries = 5
    "#;
    let error = nimbus_vault::parse::parse_toml::<FileConfig>(raw, Path::new("daemon_config.toml"))
        .unwrap_err();
    assert!(error.to_string().contains("daemon_config.toml"), "{error}");
    assert!(error.to_string().contains("unknown field"), "{error}");
}

#[test]
fn a_job_missing_a_required_field_names_the_field() {
    let raw = r#"
        vaults_path = "/srv/vaults"

        [[jobs]]
        name = "nightly"
        remote = "/etc/nimbus/backup-origin.toml"
        direction = "push"
        schedule = "0 3 * * *"
    "#;
    let error = nimbus_vault::parse::parse_toml::<FileConfig>(raw, Path::new("daemon_config.toml"))
        .unwrap_err();
    assert!(
        error.to_string().contains("missing field `vault`"),
        "{error}"
    );
    assert!(error.to_string().contains("line"), "{error}");
}

#[test]
fn an_invalid_direction_is_rejected_naming_the_job_and_field() {
    let mut job = sample_job("nightly");
    job.direction = "sync".to_string();
    let file = config_with_jobs(vec![job]);

    let error = Config::merge(file, &args(), &config_path()).unwrap_err();

    let message = format!("{error:#}");
    assert!(message.contains("job 'nightly'"), "{message}");
    assert!(message.contains("`direction`"), "{message}");
    assert!(
        message.contains("\"push\"") && message.contains("\"pull\""),
        "{message}"
    );
}

#[test]
fn duplicate_job_names_are_rejected() {
    let file = config_with_jobs(vec![sample_job("nightly"), sample_job("nightly")]);

    let error = Config::merge(file, &args(), &config_path()).unwrap_err();

    let message = error.to_string();
    assert!(message.contains("nightly"), "{message}");
    assert!(message.contains("unique"), "{message}");
}

#[test]
fn an_empty_job_name_is_rejected() {
    let file = config_with_jobs(vec![sample_job("   ")]);

    let error = Config::merge(file, &args(), &config_path()).unwrap_err();

    let message = error.to_string();
    assert!(message.contains("job #1"), "{message}");
    assert!(message.contains("`name`"), "{message}");
}

#[test]
fn an_invalid_schedule_is_rejected_with_the_job_and_a_plain_message() {
    let mut job = sample_job("nightly");
    job.schedule = "61 * * * *".to_string();
    let file = config_with_jobs(vec![job]);

    let error = Config::merge(file, &args(), &config_path()).unwrap_err();

    let message = format!("{error:#}");
    assert!(message.contains("job 'nightly'"), "{message}");
    assert!(message.contains("`schedule`"), "{message}");
    assert!(message.contains("5-field cron schedule"), "{message}");
    assert!(!message.contains("CronError"), "{message}");
}

#[test]
fn a_job_with_an_empty_remote_path_is_rejected() {
    let mut job = sample_job("nightly");
    job.remote = PathBuf::new();
    let file = config_with_jobs(vec![job]);

    let error = Config::merge(file, &args(), &config_path()).unwrap_err();

    let message = error.to_string();
    assert!(message.contains("job 'nightly'"), "{message}");
    assert!(message.contains("`remote`"), "{message}");
}

#[test]
fn relative_job_remote_paths_resolve_against_the_config_directory() {
    let mut relative = sample_job("relative");
    relative.remote = PathBuf::from("remotes/backup.toml");
    let mut absolute = sample_job("absolute");
    let absolute_remote = std::path::absolute("/etc/backup.toml").unwrap();
    absolute.remote = absolute_remote.clone();
    let file = config_with_jobs(vec![relative, absolute]);

    let config_path = std::path::absolute("/etc/nimbus/daemon_config.toml").unwrap();
    let config = Config::merge(file, &args(), &config_path).unwrap();

    assert_eq!(
        config.jobs[0].remote,
        std::path::absolute("/etc/nimbus/remotes/backup.toml").unwrap()
    );
    assert_eq!(config.jobs[1].remote, absolute_remote);
}

#[test]
fn a_config_with_jobs_round_trips_after_the_auth_and_tls_tables() {
    let file = FileConfig {
        vaults_path: Some(PathBuf::from("/vaults")),
        auth: Some(bearer()),
        tls: Some(some_tls()),
        jobs: vec![sample_job("nightly"), sample_job("hourly")],
        ..FileConfig::default()
    };

    let written = toml::to_string_pretty(&file).unwrap();
    let tls_at = written.find("[tls]").expect("tls table");
    let jobs_at = written.find("[[jobs]]").expect("jobs table");
    assert!(tls_at < jobs_at, "jobs must come last:\n{written}");

    let read_back: FileConfig = toml::from_str(&written).unwrap();
    assert_eq!(read_back.jobs, file.jobs);
    assert_eq!(read_back.tls, file.tls);
    assert!(matches!(read_back.auth, Some(AuthConfig::Bearer { .. })));

    let merged = Config::merge(read_back, &args(), &config_path()).unwrap();
    assert_eq!(merged.jobs.len(), 2);
}

#[test]
fn an_invalid_job_field_in_a_config_file_reports_path_line_and_column() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("daemon_config.toml");
    std::fs::write(
        &path,
        "vaults_path = \"/srv/vaults\"\n\n[[jobs]]\nname = \"nightly\"\nvault = \"photos\"\n\
         remote = \"/etc/backup.toml\"\ndirection = \"push\"\nschedule = \"0 3 * * *\"\n\
         force = \"yes\"\n",
    )
    .unwrap();
    let args = Args {
        config: Some(path.clone()),
        ..Args::default()
    };

    let error = Config::resolve(&args).unwrap_err();

    let message = error.to_string();
    assert!(message.contains(&path.display().to_string()), "{message}");
    assert!(message.contains("line"), "{message}");
    assert!(message.contains("column"), "{message}");
}

// --- named identities and [access] ---

#[test]
fn users_auth_and_access_tables_parse() {
    let raw = r#"
        vaults_path = "/srv/nimbus/vaults"

        [auth]
        type = "users"

        [[auth.users]]
        name = "alice"
        token_file = "/etc/nimbus/alice.token"

        [[auth.users]]
        name = "bob"
        token = "s3cr3t"

        [access]
        alice = ["photos"]
        bob = ["photos", "shared"]
    "#;

    let file: FileConfig = toml::from_str(raw).unwrap();

    match file.auth.unwrap() {
        AuthConfig::Users { users } => {
            assert_eq!(users.len(), 2);
            assert_eq!(users[0].name, "alice");
            assert_eq!(
                users[0].token_file,
                Some(PathBuf::from("/etc/nimbus/alice.token"))
            );
            assert_eq!(users[1].name, "bob");
            assert_eq!(users[1].token.as_ref().map(Secret::expose), Some("s3cr3t"));
        }
        other => panic!("expected named users, got {other:?}"),
    }
    let access = file.access.unwrap();
    assert_eq!(access.0["alice"], ["photos"]);
    assert_eq!(access.0["bob"], ["photos", "shared"]);
}

#[test]
fn a_named_bearer_table_parses_with_its_optional_name() {
    let raw = r#"
        vaults_path = "/srv/vaults"
        [auth]
        type = "bearer"
        name = "alice"
        token = "s3cr3t"
    "#;
    let file: FileConfig = toml::from_str(raw).unwrap();
    match file.auth.unwrap() {
        AuthConfig::Bearer { name, token, .. } => {
            assert_eq!(name.as_deref(), Some("alice"));
            assert_eq!(token.as_ref().map(Secret::expose), Some("s3cr3t"));
        }
        other => panic!("expected a bearer token, got {other:?}"),
    }
}

#[test]
fn the_generated_default_config_has_no_access_list_or_named_users() {
    let written = toml::to_string_pretty(&FileConfig::initial()).unwrap();
    assert!(!written.contains("access"), "{written}");
    assert!(!written.contains("users"), "{written}");
}

#[test]
fn relative_user_token_files_resolve_against_the_config_directory() {
    let file = FileConfig {
        vaults_path: Some(std::path::absolute("/vaults").unwrap()),
        auth: Some(AuthConfig::Users {
            users: vec![crate::auth::UserTokenConfig {
                name: "alice".to_string(),
                token: None,
                token_file: Some(PathBuf::from("secrets/alice.token")),
                token_env: None,
            }],
        }),
        ..FileConfig::default()
    };
    let config_path = std::path::absolute("/etc/nimbus/daemon_config.toml").unwrap();
    let config = Config::merge(file, &args(), &config_path).unwrap();
    match config.auth {
        AuthConfig::Users { users } => assert_eq!(
            users[0].token_file,
            Some(std::path::absolute("/etc/nimbus/secrets/alice.token").unwrap())
        ),
        other => panic!("expected named users, got {other:?}"),
    }
}

#[test]
fn an_access_identity_must_be_configured_in_auth() {
    let file = FileConfig {
        vaults_path: Some(PathBuf::from("/vaults")),
        auth: Some(bearer()),
        access: Some(AccessConfig(BTreeMap::from([(
            "alice".to_string(),
            vec!["photos".to_string()],
        )]))),
        ..FileConfig::default()
    };
    let error = Config::merge(file, &args(), &config_path()).unwrap_err();
    let message = format!("{error:#}");
    assert!(message.contains("identity 'alice'"), "{message}");
    assert!(message.contains("bearer"), "{message}");
}

#[test]
fn an_access_identity_that_is_not_a_safe_name_is_refused() {
    let file = FileConfig {
        vaults_path: Some(PathBuf::from("/vaults")),
        auth: Some(bearer()),
        access: Some(AccessConfig(BTreeMap::from([(
            "../escape".to_string(),
            vec!["photos".to_string()],
        )]))),
        ..FileConfig::default()
    };
    let error = format!(
        "{:#}",
        Config::merge(file, &args(), &config_path()).unwrap_err()
    );
    assert!(error.contains("start"), "{error}");
}

#[test]
fn an_empty_vault_grant_is_refused() {
    let file = FileConfig {
        vaults_path: Some(PathBuf::from("/vaults")),
        auth: Some(bearer()),
        access: Some(AccessConfig(BTreeMap::from([(
            "bearer".to_string(),
            vec![" ".to_string()],
        )]))),
        ..FileConfig::default()
    };
    let error = format!(
        "{:#}",
        Config::merge(file, &args(), &config_path()).unwrap_err()
    );
    assert!(error.contains("must name a vault"), "{error}");
}

#[test]
fn access_keys_that_differ_only_in_case_are_refused() {
    let named_user = |name: &str, token: &str| crate::auth::UserTokenConfig {
        name: name.to_string(),
        token: Some(token.into()),
        token_file: None,
        token_env: None,
    };
    // Two [access] keys differing only in case.
    let file = FileConfig {
        vaults_path: Some(PathBuf::from("/vaults")),
        auth: Some(AuthConfig::Users {
            users: vec![named_user("Alice", "a"), named_user("Bob", "b")],
        }),
        access: Some(AccessConfig(BTreeMap::from([
            ("Alice".to_string(), vec!["photos".to_string()]),
            ("alice".to_string(), vec!["photos".to_string()]),
        ]))),
        ..FileConfig::default()
    };
    let error = format!(
        "{:#}",
        Config::merge(file, &args(), &config_path()).unwrap_err()
    );
    assert!(error.contains("differ only in case"), "{error}");

    // An [access] key differing from the configured identity only in case.
    let file = FileConfig {
        vaults_path: Some(PathBuf::from("/vaults")),
        auth: Some(AuthConfig::Users {
            users: vec![named_user("Alice", "a")],
        }),
        access: Some(AccessConfig(BTreeMap::from([(
            "alice".to_string(),
            vec!["photos".to_string()],
        )]))),
        ..FileConfig::default()
    };
    let error = format!(
        "{:#}",
        Config::merge(file, &args(), &config_path()).unwrap_err()
    );
    assert!(error.contains("differs only in case"), "{error}");
    assert!(error.contains("case-sensitively"), "{error}");

    // The exact configured spelling still works.
    let file = FileConfig {
        vaults_path: Some(PathBuf::from("/vaults")),
        auth: Some(AuthConfig::Users {
            users: vec![named_user("Alice", "a")],
        }),
        access: Some(AccessConfig(BTreeMap::from([(
            "Alice".to_string(),
            vec!["photos".to_string()],
        )]))),
        ..FileConfig::default()
    };
    Config::merge(file, &args(), &config_path()).unwrap();
}

#[test]
fn configs_without_an_access_list_still_merge() {
    let file = FileConfig {
        vaults_path: Some(PathBuf::from("/vaults")),
        auth: Some(bearer()),
        ..FileConfig::default()
    };
    let config = Config::merge(file, &args(), &config_path()).unwrap();
    assert!(config.access.is_none());
}

#[test]
fn validate_refuses_named_user_tokens_over_plain_http_on_a_reachable_address() {
    let named = AuthConfig::Users {
        users: vec![crate::auth::UserTokenConfig {
            name: "alice".to_string(),
            token: Some("s3cr3t".into()),
            token_file: None,
            token_env: None,
        }],
    };
    let error = config_with("0.0.0.0:8080", named).validate().unwrap_err();
    assert!(error.to_string().contains("plain HTTP"), "{error}");
}
