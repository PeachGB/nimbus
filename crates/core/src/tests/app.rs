use super::*;
use crate::queue::{ConfirmedKind, JobOperation};
use nimbus_vault::origin::fs::OriginFileSystem;

fn fs_vault(name: &str, root: PathBuf) -> Vault {
    let origin = OriginFileSystem::new(root);
    Vault::from_parts(name.to_string(), Arc::new(origin), ObjectId::from("")).unwrap()
}

/// An fs-backed vault wrapped in `OriginVault`, so reads pass through the inner vault's cache.
fn fs_vault_through_origin_vault(name: &str, root: PathBuf) -> Vault {
    use nimbus_vault::origin::vault::OriginVault;

    let inner = Arc::new(fs_vault("inner", root));
    Vault::from_parts(
        name.to_string(),
        Arc::new(OriginVault::new(inner)),
        ObjectId::from(""),
    )
    .unwrap()
}

fn make_app(vaults: HashMap<String, Vault>) -> App {
    App {
        shared: Arc::new(Shared::new(vaults)),
        vault_configs: HashMap::new(),
        cwd: ObjectId::from(APP_ROOT_ID),
        cwd_path: PathBuf::from("/"),
        current_vault: None,
        // Never the real session file: anything calling `save()` (new_vault, forget_vault)
        // would otherwise rewrite the developer's own vault registry from a test run.
        state_path: scratch_state_path(),
        saved_session: None,
        registered: HashSet::new(),
        forgotten: HashSet::new(),
        warnings: Vec::new(),
    }
}

/// A unique throwaway path for a test app's `save()` target.
fn scratch_state_path() -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir()
        .join("nimbus-test-state")
        .join(format!("{}-{n}.toml", std::process::id()))
}

// --- resolve_relative / normalize ---

#[test]
fn resolve_relative_absolute_input_ignores_current() {
    let result = App::resolve_relative(Path::new("/some/where"), "/other/place");
    assert_eq!(result, PathBuf::from("/other/place"));
}

#[test]
fn resolve_relative_relative_input_appends_to_current() {
    let result = App::resolve_relative(Path::new("/docs"), "notes");
    assert_eq!(result, PathBuf::from("/docs/notes"));
}

#[test]
fn resolve_relative_handles_parent_dir() {
    let result = App::resolve_relative(Path::new("/docs/2024"), "..");
    assert_eq!(result, PathBuf::from("/docs"));
}

#[test]
fn resolve_relative_parent_dir_at_root_stays_at_root() {
    let result = App::resolve_relative(Path::new("/"), "..");
    assert_eq!(result, PathBuf::from("/"));
}

#[test]
fn resolve_relative_handles_current_dir_component() {
    let result = App::resolve_relative(Path::new("/docs"), "./notes");
    assert_eq!(result, PathBuf::from("/docs/notes"));
}

// --- resolve_local_path ---

#[test]
fn resolve_local_path_within_root_returns_relative_vault_path() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("notes.txt"), b"hi").unwrap();
    let canonical = root.path().canonicalize().unwrap();

    let result =
        App::resolve_local_path_in(&canonical, root.path().join("notes.txt").to_str().unwrap())
            .unwrap();
    assert_eq!(result, PathBuf::from("/notes.txt"));
}

#[test]
fn resolve_local_path_outside_root_is_rejected() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.txt"), b"hi").unwrap();
    let canonical = root.path().canonicalize().unwrap();

    let result = App::resolve_local_path_in(
        &canonical,
        outside.path().join("secret.txt").to_str().unwrap(),
    );
    assert!(result.is_err());
}

#[test]
fn resolve_local_path_nonexistent_path_errors() {
    let root = tempfile::tempdir().unwrap();
    let canonical = root.path().canonicalize().unwrap();

    let result = App::resolve_local_path_in(
        &canonical,
        root.path().join("missing.txt").to_str().unwrap(),
    );
    assert!(result.is_err());
}

#[test]
fn resolve_local_path_errors_when_no_local_vault_configured() {
    let app = make_app(HashMap::new());
    let result = app.plan_put("/tmp".to_string(), None, None, false);
    assert!(result.is_err());
}

// --- local_vault_directory ---

fn app_with_local_root(root: &std::path::Path) -> App {
    let mut vaults = HashMap::new();
    vaults.insert(
        LOCAL_VAULT_NAME.to_string(),
        fs_vault(LOCAL_VAULT_NAME, root.to_path_buf()),
    );
    make_app(vaults)
}

#[test]
fn local_vault_directory_maps_a_folder_inside_the_local_root() {
    let root = tempfile::tempdir().unwrap();
    let docs = root.path().join("docs").join("notes");
    std::fs::create_dir_all(&docs).unwrap();
    let app = app_with_local_root(root.path());

    assert_eq!(
        app.local_vault_directory(&docs).unwrap(),
        PathBuf::from("/docs/notes")
    );
    assert_eq!(
        app.local_vault_directory(root.path()).unwrap(),
        PathBuf::from("/")
    );
}

#[test]
fn local_vault_directory_rejects_a_file_inside_the_local_root() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("notes.txt"), b"hi").unwrap();
    let app = app_with_local_root(root.path());

    let error = app
        .local_vault_directory(&root.path().join("notes.txt"))
        .unwrap_err();
    assert!(error.to_string().contains("not a folder"), "{error}");
}

#[test]
fn local_vault_directory_rejects_a_folder_outside_the_local_root() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let app = app_with_local_root(root.path());

    let error = app.local_vault_directory(outside.path()).unwrap_err();
    assert!(
        error.to_string().contains("outside the local vault"),
        "{error}"
    );
}

#[cfg(unix)]
#[test]
fn local_vault_directory_rejects_a_link_that_points_outside_the_local_root() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), root.path().join("escape")).unwrap();
    let app = app_with_local_root(root.path());

    let error = app
        .local_vault_directory(&root.path().join("escape"))
        .unwrap_err();
    assert!(
        error.to_string().contains("outside the local vault"),
        "{error}"
    );
}

#[test]
fn local_vault_directory_rejects_a_missing_path() {
    let root = tempfile::tempdir().unwrap();
    let app = app_with_local_root(root.path());

    let error = app
        .local_vault_directory(&root.path().join("missing"))
        .unwrap_err();
    assert!(error.to_string().contains("doesn't exist"), "{error}");
}

#[test]
fn local_vault_directory_errors_when_no_local_vault_configured() {
    let dir = tempfile::tempdir().unwrap();
    let app = make_app(HashMap::new());
    let error = app.local_vault_directory(dir.path()).unwrap_err();
    assert!(error.to_string().contains("local vault"), "{error}");
}

// --- select ---

#[test]
fn select_sets_current_vault_and_resets_cwd() {
    let root = tempfile::tempdir().unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);

    app.select("v1".to_string()).unwrap();
    assert_eq!(app.current_vault.as_deref(), Some("v1"));
    assert_eq!(app.cwd_path, PathBuf::from("/"));
    assert_eq!(app.cwd.as_str(), "");
}

#[test]
fn select_unknown_vault_errors() {
    let mut app = make_app(HashMap::new());
    assert!(app.select("missing".to_string()).is_err());
}

// --- new ---

#[test]
fn new_registers_vault_from_config_file() {
    let data_dir = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let config_path = config_dir.path().join("vault.toml");
    std::fs::write(
        &config_path,
        format!(
            "name = \"my-vault\"\n\n[origin_config]\ntype = \"fs\"\nroot = '{}'\n",
            data_dir.path().display()
        ),
    )
    .unwrap();

    let mut app = make_app(HashMap::new());
    app.new_vault(config_path.clone()).unwrap();

    assert!(app.handle().has_vault("my-vault"));
    assert_eq!(
        app.vault_configs.get("my-vault"),
        Some(&config_path.canonicalize().unwrap())
    );
}

/// Writes a vault config naming `name` and returns its path.
fn write_vault_config(dir: &std::path::Path, file: &str, name: &str) -> PathBuf {
    let data_dir = dir.join(format!("{file}-data"));
    std::fs::create_dir_all(&data_dir).unwrap();
    let path = dir.join(file);
    std::fs::write(
        &path,
        format!(
            "name = \"{name}\"\n\n[origin_config]\ntype = \"fs\"\nroot = '{}'\n",
            data_dir.display()
        ),
    )
    .unwrap();
    path
}

#[test]
fn new_vault_refuses_a_name_already_taken_by_a_different_config() {
    let dir = tempfile::tempdir().unwrap();
    let first = write_vault_config(dir.path(), "first.toml", "shared-name");
    let second = write_vault_config(dir.path(), "second.toml", "shared-name");

    let mut app = make_app(HashMap::new());
    app.new_vault(first.clone()).unwrap();

    // Silently replacing would leave the first vault unreachable with nothing pointing at it.
    assert!(app.new_vault(second).is_err());
    assert_eq!(
        app.vault_configs.get("shared-name"),
        Some(&first.canonicalize().unwrap())
    );
}

#[test]
fn new_vault_re_registering_the_same_config_is_allowed() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_vault_config(dir.path(), "v.toml", "reloadable");

    let mut app = make_app(HashMap::new());
    app.new_vault(path.clone()).unwrap();
    // Re-registering is how an edit to the config file gets picked up.
    app.new_vault(path.clone()).unwrap();
    assert_eq!(
        app.vault_configs.get("reloadable"),
        Some(&path.canonicalize().unwrap())
    );
}

#[test]
fn registering_a_vault_reports_whether_it_replaced_a_registration() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_vault_config(dir.path(), "v.toml", "reloadable");

    let mut app = make_app(HashMap::new());
    let first = app.register_vault_outcome(path.clone()).unwrap();
    assert_eq!(
        first,
        VaultRegistration {
            name: "reloadable".into(),
            replaced: false,
        }
    );
    let second = app.register_vault_outcome(path.clone()).unwrap();
    assert_eq!(
        second,
        VaultRegistration {
            name: "reloadable".into(),
            replaced: true,
        }
    );
    // The older callers still receive just the name.
    assert_eq!(app.register_vault(path).unwrap(), "reloadable");
}

#[tokio::test]
async fn reloading_a_focused_vault_clears_its_position_and_reports_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let old_root = dir.path().join("old");
    let new_root = dir.path().join("new");
    std::fs::create_dir_all(old_root.join("docs")).unwrap();
    std::fs::write(old_root.join("docs/notes"), b"original").unwrap();
    std::fs::create_dir_all(&new_root).unwrap();
    std::fs::write(new_root.join("notes"), b"replacement").unwrap();
    let path = dir.path().join("a.toml");
    write_config_at(&path, "A", &old_root);

    let mut app = App::with_session_file(dir.path().join("session.toml"));
    let first = app.register_vault_outcome(path.clone()).unwrap();
    assert!(!first.replaced);
    app.select("A".into()).unwrap();
    app.cd(Some("docs".into())).await.unwrap();
    app.saved_session = Some(("A".into(), PathBuf::from("/docs")));
    let old_binding = app.handle().bind("A").unwrap();

    write_config_at(&path, "A", &new_root);
    let second = app.register_vault_outcome(path).unwrap();
    assert_eq!(
        second,
        VaultRegistration {
            name: "A".into(),
            replaced: true,
        }
    );
    assert_eq!(app.current_vault, None);
    assert_eq!(app.cwd, ObjectId::from(APP_ROOT_ID));
    assert_eq!(app.cwd_path, PathBuf::from("/"));
    assert_eq!(app.saved_session, None);
    let saved = App::read_state(&app.state_path).unwrap().unwrap();
    assert_eq!(saved.current_vault, None);
    assert_eq!(saved.cwd_path, Some(PathBuf::from("/")));

    let new_binding = app.handle().bind("A").unwrap();
    assert_ne!(old_binding, new_binding);
    let stale = app
        .handle()
        .list_at(&old_binding, Path::new("/docs"))
        .await
        .unwrap_err();
    assert!(is_stale_registration(&stale), "{stale:#}");
    let listed = app
        .handle()
        .list_at(&new_binding, Path::new("/"))
        .await
        .unwrap();
    assert_eq!(
        listed.iter().map(|o| o.get_name()).collect::<Vec<_>>(),
        ["notes"]
    );
}

#[tokio::test]
async fn a_failed_reload_save_restores_the_session_position_and_old_registration() {
    let dir = tempfile::tempdir().unwrap();
    let old_root = dir.path().join("old");
    let new_root = dir.path().join("new");
    std::fs::create_dir_all(old_root.join("docs")).unwrap();
    std::fs::write(old_root.join("docs/notes"), b"original").unwrap();
    std::fs::create_dir_all(&new_root).unwrap();
    std::fs::write(new_root.join("notes"), b"replacement").unwrap();
    let path = dir.path().join("a.toml");
    write_config_at(&path, "A", &old_root);

    let mut app = App::with_session_file(dir.path().join("session.toml"));
    app.register_vault(path.clone()).unwrap();
    app.select("A".into()).unwrap();
    app.cd(Some("docs".into())).await.unwrap();
    app.saved_session = Some(("A".into(), PathBuf::from("/docs")));
    let old_binding = app.handle().bind("A").unwrap();
    let old_cwd = app.cwd.clone();

    // Turn the state file into a directory so saving the registry fails.
    std::fs::remove_file(&app.state_path).unwrap();
    std::fs::create_dir(&app.state_path).unwrap();
    write_config_at(&path, "A", &new_root);
    let error = app.register_vault_outcome(path).unwrap_err();
    assert!(
        format!("{error:#}").contains("Couldn't save the vault registry."),
        "{error:#}"
    );

    assert_eq!(app.current_vault.as_deref(), Some("A"));
    assert_eq!(app.cwd, old_cwd);
    assert_eq!(app.cwd_path, PathBuf::from("/docs"));
    assert_eq!(
        app.saved_session,
        Some(("A".into(), PathBuf::from("/docs")))
    );
    assert_eq!(app.bind("A").unwrap(), old_binding);
    assert!(app.vault_configs.contains_key("A"));
    let listed = app
        .handle()
        .list_at(&old_binding, Path::new("/docs"))
        .await
        .unwrap();
    assert_eq!(
        listed.iter().map(|o| o.get_name()).collect::<Vec<_>>(),
        ["notes"]
    );
}

/// `path` (absolute) spelled relative to `from`, without touching the filesystem. `None` when
/// the two roots differ (on Windows, different drives), where no relative path can name it.
fn relative_between(from: &Path, to: &Path) -> Option<PathBuf> {
    use std::path::Component;

    let from: Vec<Component<'_>> = from.components().collect();
    let to: Vec<Component<'_>> = to.components().collect();
    let root_len = |parts: &[Component<'_>]| {
        parts
            .iter()
            .take_while(|component| !matches!(component, Component::Normal(_)))
            .count()
    };
    let (from_root, to_root) = (root_len(&from), root_len(&to));
    if from[..from_root] != to[..to_root] {
        return None;
    }
    let mut common = from_root;
    while common < from.len() && common < to.len() && from[common] == to[common] {
        common += 1;
    }
    let mut relative = PathBuf::new();
    for component in &from[common..] {
        match component {
            Component::Normal(_) | Component::ParentDir => relative.push(".."),
            _ => return None,
        }
    }
    for component in &to[common..] {
        relative.push(component.as_os_str());
    }
    Some(relative)
}

/// `path` (absolute) spelled relative to the current directory, the way a session written
/// before registration canonicalized paths could hold it, without changing the cwd.
fn relative_from_cwd(path: &Path) -> Option<PathBuf> {
    relative_between(&std::env::current_dir().unwrap(), path)
}

/// A scratch directory that can be named relative to the current directory on every platform:
/// the system temp directory when it shares a root with the cwd, otherwise a directory under
/// the cwd itself (Windows cannot spell a path on another drive relatively).
fn relative_scratch_dir() -> tempfile::TempDir {
    let cwd = std::env::current_dir().unwrap();
    let system = tempfile::tempdir().unwrap();
    if relative_between(&cwd, system.path()).is_some() {
        system
    } else {
        drop(system);
        tempfile::Builder::new()
            .prefix(".nimbus-test-")
            .tempdir_in(cwd)
            .unwrap()
    }
}

#[test]
fn new_vault_updates_an_old_relative_entry_for_the_same_config() {
    let dir = relative_scratch_dir();
    let path = write_vault_config(dir.path(), "v.toml", "upgraded");
    let relative = relative_from_cwd(&path).expect("the scratch directory is reachable relatively");
    let mut app = make_app(HashMap::new());
    app.vault_configs.insert("upgraded".to_string(), relative);

    app.new_vault(path.clone()).unwrap();

    assert_eq!(
        app.vault_configs.get("upgraded"),
        Some(&path.canonicalize().unwrap())
    );
}

#[test]
fn new_vault_stores_the_canonical_absolute_path() {
    let dir = relative_scratch_dir();
    let path = write_vault_config(dir.path(), "v.toml", "canonical");
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    // Relative to the cwd and with a `..` in it: two ways a typed path differs from the file.
    let typed = relative_from_cwd(&dir.path().join("sub/../v.toml"))
        .expect("the scratch directory is reachable relatively");

    let mut app = make_app(HashMap::new());
    app.new_vault(typed).unwrap();

    let stored = app.vault_configs.get("canonical").unwrap();
    assert!(stored.is_absolute());
    assert_eq!(stored, &path.canonicalize().unwrap());
}

#[test]
fn new_vault_names_a_config_that_does_not_exist() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.toml");
    let mut app = make_app(HashMap::new());
    let error = app.new_vault(missing.clone()).unwrap_err().to_string();
    assert!(error.contains(&missing.display().to_string()), "{error}");
}

#[test]
fn forget_vault_frees_the_name_for_a_different_config() {
    let dir = tempfile::tempdir().unwrap();
    let first = write_vault_config(dir.path(), "first.toml", "shared-name");
    let second = write_vault_config(dir.path(), "second.toml", "shared-name");

    let mut app = make_app(HashMap::new());
    app.new_vault(first).unwrap();
    app.forget_vault("shared-name".to_string()).unwrap();

    app.new_vault(second.clone()).unwrap();
    assert_eq!(
        app.vault_configs.get("shared-name"),
        Some(&second.canonicalize().unwrap())
    );
}

// --- cd ---

#[tokio::test]
async fn cd_at_root_level_selects_vault_and_recurses_into_remaining_path() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("docs")).unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);

    app.cd(Some("v1/docs".to_string())).await.unwrap();

    assert_eq!(app.current_vault.as_deref(), Some("v1"));
    assert_eq!(app.cwd_path, PathBuf::from("/docs"));
}

#[tokio::test]
async fn cd_within_vault_resolves_relative_to_cwd() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("docs")).unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();
    app.cd(Some("docs".to_string())).await.unwrap();
    assert_eq!(app.cwd_path, PathBuf::from("/docs"));

    app.cd(Some("..".to_string())).await.unwrap();
    assert_eq!(app.cwd_path, PathBuf::from("/"));
}

#[tokio::test]
async fn cd_unknown_path_component_errors() {
    let root = tempfile::tempdir().unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    let result = app.cd(Some("missing".to_string())).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn cd_at_root_level_with_unknown_vault_errors() {
    let mut app = make_app(HashMap::new());
    let result = app.cd(Some("missing".to_string())).await;
    assert!(result.is_err());
}

// --- session persistence ---

#[tokio::test]
async fn restore_session_returns_to_the_saved_vault_and_directory() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("docs/2024")).unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.saved_session = Some(("v1".to_string(), PathBuf::from("/docs/2024")));

    app.restore_session().await.unwrap();

    assert_eq!(app.current_vault.as_deref(), Some("v1"));
    assert_eq!(app.cwd_path, PathBuf::from("/docs/2024"));
}

#[tokio::test]
async fn restore_session_falls_back_to_the_vault_root_when_the_directory_is_gone() {
    let root = tempfile::tempdir().unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.saved_session = Some(("v1".to_string(), PathBuf::from("/gone")));

    app.restore_session().await.unwrap();

    assert_eq!(app.current_vault.as_deref(), Some("v1"));
    assert_eq!(app.cwd_path, PathBuf::from("/"));
}

#[tokio::test]
async fn restore_session_falls_back_to_the_app_root_when_the_vault_is_gone() {
    let mut app = make_app(HashMap::new());
    app.saved_session = Some(("forgotten".to_string(), PathBuf::from("/docs")));

    app.restore_session().await.unwrap();

    assert_eq!(app.current_vault, None);
    assert_eq!(app.cwd_path, PathBuf::from("/"));
}

/// A vault that's registered but didn't open this run (its `token_env` isn't exported, say) is
/// a *temporary* failure, so the saved position has to survive it — otherwise the next `save()`
/// resets you to the root and where you were is gone for good.
#[tokio::test]
async fn restore_session_keeps_the_position_of_a_registered_vault_that_didnt_open() {
    let mut app = make_app(HashMap::new());
    app.vault_configs
        .insert("v1".to_string(), PathBuf::from("/does/not/build.toml"));
    app.saved_session = Some(("v1".to_string(), PathBuf::from("/docs")));

    app.restore_session().await.unwrap();

    // Not restored — the vault isn't open — but not forgotten either.
    assert_eq!(app.current_vault, None);
    assert_eq!(
        app.saved_session,
        Some(("v1".to_string(), PathBuf::from("/docs")))
    );

    app.save().unwrap();
    let raw = std::fs::read_to_string(&app.state_path).unwrap();
    let saved: SavedState = toml::from_str(&raw).unwrap();
    assert_eq!(saved.current_vault.as_deref(), Some("v1"));
    assert_eq!(saved.cwd_path, Some(PathBuf::from("/docs")));
}

/// The other half of the rule above: a vault that isn't in the registry at all is really gone,
/// so its position goes too rather than warning on every run forever.
#[tokio::test]
async fn restore_session_drops_the_position_of_an_unregistered_vault() {
    let mut app = make_app(HashMap::new());
    app.saved_session = Some(("forgotten".to_string(), PathBuf::from("/docs")));

    app.restore_session().await.unwrap();

    assert_eq!(app.saved_session, None);

    app.save().unwrap();
    let raw = std::fs::read_to_string(&app.state_path).unwrap();
    let saved: SavedState = toml::from_str(&raw).unwrap();
    assert_eq!(saved.current_vault, None);
}

#[tokio::test]
async fn save_then_init_round_trips_the_current_vault_and_directory() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("docs")).unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();
    app.cd(Some("docs".to_string())).await.unwrap();
    app.save().unwrap();

    let raw = std::fs::read_to_string(&app.state_path).unwrap();
    let saved: SavedState = toml::from_str(&raw).unwrap();
    assert_eq!(saved.current_vault.as_deref(), Some("v1"));
    assert_eq!(saved.cwd_path, Some(PathBuf::from("/docs")));
}

#[test]
fn save_keeps_a_session_that_was_never_restored() {
    let mut app = make_app(HashMap::new());
    app.saved_session = Some(("v1".to_string(), PathBuf::from("/docs")));

    app.save().unwrap();

    let raw = std::fs::read_to_string(&app.state_path).unwrap();
    let saved: SavedState = toml::from_str(&raw).unwrap();
    assert_eq!(saved.current_vault.as_deref(), Some("v1"));
    assert_eq!(saved.cwd_path, Some(PathBuf::from("/docs")));
}

#[test]
fn a_state_file_without_session_keys_still_loads() {
    let saved: SavedState = toml::from_str("[vault_configs]\n").unwrap();
    assert_eq!(saved.current_vault, None);
    assert_eq!(saved.cwd_path, None);
}

// --- ls ---

#[tokio::test]
async fn ls_with_no_current_vault_delegates_to_vaults() {
    let app = make_app(HashMap::new());
    assert!(app.ls().await.is_ok());
}

#[tokio::test]
async fn ls_lists_current_vault_contents() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"), b"hi").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    assert!(app.ls().await.is_ok());
}

// --- put / get ---

#[tokio::test]
async fn put_copies_local_file_into_target_vault() {
    let local_root = tempfile::tempdir().unwrap();
    std::fs::write(local_root.path().join("note.txt"), b"hello").unwrap();
    let target_root = tempfile::tempdir().unwrap();

    let mut vaults = HashMap::new();
    vaults.insert(
        LOCAL_VAULT_NAME.to_string(),
        fs_vault(LOCAL_VAULT_NAME, local_root.path().to_path_buf()),
    );
    vaults.insert(
        "v1".to_string(),
        fs_vault("v1", target_root.path().to_path_buf()),
    );
    let mut app = make_app(vaults);

    let source = local_root.path().join("note.txt");
    app.put(
        source.to_str().unwrap().to_string(),
        Some("v1".to_string()),
        None,
    )
    .await
    .unwrap();

    let contents = std::fs::read(target_root.path().join("note.txt")).unwrap();
    assert_eq!(contents, b"hello");
}

#[tokio::test]
async fn put_without_local_vault_errors() {
    let target_root = tempfile::tempdir().unwrap();
    let mut vaults = HashMap::new();
    vaults.insert(
        "v1".to_string(),
        fs_vault("v1", target_root.path().to_path_buf()),
    );
    let mut app = make_app(vaults);

    let result = app
        .put("/nope".to_string(), Some("v1".to_string()), None)
        .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn get_copies_vault_file_into_local_root() {
    let source_root = tempfile::tempdir().unwrap();
    std::fs::write(source_root.path().join("note.txt"), b"remote-data").unwrap();
    let local_root = tempfile::tempdir().unwrap();

    let mut vaults = HashMap::new();
    vaults.insert(
        "v1".to_string(),
        fs_vault("v1", source_root.path().to_path_buf()),
    );
    vaults.insert(
        LOCAL_VAULT_NAME.to_string(),
        fs_vault(LOCAL_VAULT_NAME, local_root.path().to_path_buf()),
    );
    let mut app = make_app(vaults);

    app.get(
        "note.txt".to_string(),
        Some("v1".to_string()),
        Some(local_root.path().to_str().unwrap().to_string()),
    )
    .await
    .unwrap();

    let contents = std::fs::read(local_root.path().join("note.txt")).unwrap();
    assert_eq!(contents, b"remote-data");
}

#[tokio::test]
async fn get_without_a_destination_lands_in_the_local_root() {
    let source_root = tempfile::tempdir().unwrap();
    std::fs::write(source_root.path().join("note.txt"), b"remote-data").unwrap();
    let local_root = tempfile::tempdir().unwrap();

    let mut vaults = HashMap::new();
    vaults.insert(
        "v1".to_string(),
        fs_vault("v1", source_root.path().to_path_buf()),
    );
    vaults.insert(
        LOCAL_VAULT_NAME.to_string(),
        fs_vault(LOCAL_VAULT_NAME, local_root.path().to_path_buf()),
    );
    let mut app = make_app(vaults);

    // No destination: this must not depend on the process's working directory, which is
    // almost never inside the local root.
    app.get("note.txt".to_string(), Some("v1".to_string()), None)
        .await
        .unwrap();

    assert_eq!(
        std::fs::read(local_root.path().join("note.txt")).unwrap(),
        b"remote-data"
    );
}

/// The mtime a file has when an `EditAfterListOrigin` lists it, and the one its edit leaves.
const LISTED_MTIME: std::time::Duration = std::time::Duration::from_secs(1_600_000_000);
const EDITED_MTIME: std::time::Duration = std::time::Duration::from_secs(1_700_000_000);
const EDITED_BYTES: &[u8] = b"edited after the listing";

fn set_path_mtime(path: &Path, mtime: std::time::Duration) {
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + mtime)
        .unwrap();
}

fn write_file_at(path: &Path, bytes: &[u8], mtime: std::time::Duration) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, bytes).unwrap();
    set_path_mtime(path, mtime);
}

fn write_note(root: &Path, bytes: &[u8], mtime: std::time::Duration) {
    write_file_at(&root.join("note.txt"), bytes, mtime);
}

/// An fs origin that runs `on_list` once, right after it returns a listing of `trigger`. A
/// path resolution lists its parent first, so an edit made before the transfer starts would be
/// seen by the transfer's own `get_fresh`; triggering on the copied folder's listing leaves the
/// snapshot holding its old metadata, which is the race the copy's per-file refresh covers.
struct EditAfterListOrigin {
    inner: OriginFileSystem,
    trigger: ObjectId,
    on_list: Box<dyn Fn() + Send + Sync>,
    edited: std::sync::atomic::AtomicBool,
}

impl EditAfterListOrigin {
    fn new(root: &Path, trigger: ObjectId, on_list: impl Fn() + Send + Sync + 'static) -> Self {
        EditAfterListOrigin {
            inner: OriginFileSystem::new(root.to_path_buf()),
            trigger,
            on_list: Box::new(on_list),
            edited: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

#[async_trait::async_trait]
impl nimbus_vault::origin::Origin for EditAfterListOrigin {
    async fn fetch(&self, id: &ObjectId) -> nimbus_vault::VaultResult<ByteStream> {
        self.inner.fetch(id).await
    }
    async fn list(&self, id: &ObjectId) -> nimbus_vault::VaultResult<Vec<Object>> {
        let children = self.inner.list(id).await?;
        if id == &self.trigger && !self.edited.swap(true, std::sync::atomic::Ordering::SeqCst) {
            (self.on_list)();
        }
        Ok(children)
    }
    async fn get(&self, id: &ObjectId) -> nimbus_vault::VaultResult<Object> {
        self.inner.get(id).await
    }
    async fn put(
        &self,
        object: &mut Object,
        destination: &ObjectId,
    ) -> nimbus_vault::VaultResult<Object> {
        self.inner.put(object, destination).await
    }
    async fn send(&self, object: &Object, payload: ByteStream) -> nimbus_vault::VaultResult<()> {
        self.inner.send(object, payload).await
    }
    async fn delete(&self, id: &ObjectId) -> nimbus_vault::VaultResult<()> {
        self.inner.delete(id).await
    }
}

/// A vault `name` on [`EditAfterListOrigin`], holding a `note.txt` that is about to be edited
/// after the root listing.
fn vault_edited_after_listing(name: &str, root: &Path) -> Vault {
    write_note(root, b"listed", LISTED_MTIME);
    let root_for_edit = root.to_path_buf();
    let origin = EditAfterListOrigin::new(root, ObjectId::from(""), move || {
        write_note(&root_for_edit, EDITED_BYTES, EDITED_MTIME)
    });
    Vault::from_parts(name.to_string(), Arc::new(origin), ObjectId::from("")).unwrap()
}

/// A vault `name` whose `folder/note.txt` is edited right after `folder` is listed.
fn vault_with_note_edited_after_listing(folder: &str, name: &str, root: &Path) -> Vault {
    write_file_at(&root.join(folder).join("note.txt"), b"listed", LISTED_MTIME);
    let note = root.join(folder).join("note.txt");
    let origin = EditAfterListOrigin::new(root, ObjectId::from(folder), move || {
        write_file_at(&note, EDITED_BYTES, EDITED_MTIME);
    });
    Vault::from_parts(name.to_string(), Arc::new(origin), ObjectId::from("")).unwrap()
}

/// Asserts that the file at `path` has the edited bytes and the edited mtime.
fn assert_file_copied_the_edit(path: &Path) {
    assert_eq!(std::fs::read(path).unwrap(), EDITED_BYTES);
    assert_eq!(
        std::fs::metadata(path).unwrap().modified().unwrap(),
        std::time::UNIX_EPOCH + EDITED_MTIME,
        "the copy must carry the mtime of the bytes it holds"
    );
}

/// Asserts that `note.txt` under `root` has the edited bytes and the edited mtime.
fn assert_copied_the_edit(root: &Path) {
    assert_file_copied_the_edit(&root.join("note.txt"));
}

#[tokio::test]
async fn put_stamps_the_copy_with_the_mtime_of_a_source_edited_after_listing() {
    let local_root = tempfile::tempdir().unwrap();
    let target_root = tempfile::tempdir().unwrap();
    let app = make_app(HashMap::from([
        (
            LOCAL_VAULT_NAME.to_string(),
            vault_edited_after_listing(LOCAL_VAULT_NAME, local_root.path()),
        ),
        (
            "v1".to_string(),
            fs_vault("v1", target_root.path().to_path_buf()),
        ),
    ]));
    let handle = app.handle();
    let local = handle.bind(LOCAL_VAULT_NAME).unwrap();
    let target = handle.bind("v1").unwrap();

    handle
        .put_resolved(
            Path::new("/note.txt"),
            &local,
            &target,
            Path::new("/"),
            false,
            None,
        )
        .await
        .unwrap();

    assert_copied_the_edit(target_root.path());
}

#[tokio::test]
async fn get_stamps_the_copy_with_the_mtime_of_a_source_edited_after_listing() {
    let source_root = tempfile::tempdir().unwrap();
    let local_root = tempfile::tempdir().unwrap();
    let app = make_app(HashMap::from([
        (
            "v1".to_string(),
            vault_edited_after_listing("v1", source_root.path()),
        ),
        (
            LOCAL_VAULT_NAME.to_string(),
            fs_vault(LOCAL_VAULT_NAME, local_root.path().to_path_buf()),
        ),
    ]));
    let handle = app.handle();
    let source = handle.bind("v1").unwrap();
    let local = handle.bind(LOCAL_VAULT_NAME).unwrap();

    handle
        .get_resolved(
            &source,
            Path::new("/note.txt"),
            &local,
            Path::new("/"),
            false,
            None,
        )
        .await
        .unwrap();

    assert_copied_the_edit(local_root.path());
}

#[tokio::test]
async fn folder_copy_stamps_a_file_edited_after_listing_with_edited_bytes_and_mtime() {
    let source_root = tempfile::tempdir().unwrap();
    let dest_root = tempfile::tempdir().unwrap();
    let mut app = make_app(HashMap::from([
        (
            "source".to_string(),
            vault_with_note_edited_after_listing("docs", "source", source_root.path()),
        ),
        (
            "dest".to_string(),
            fs_vault("dest", dest_root.path().to_path_buf()),
        ),
    ]));

    app.cp(
        "docs".to_string(),
        "dest:/".to_string(),
        Some("source".to_string()),
    )
    .await
    .unwrap();

    assert_file_copied_the_edit(&dest_root.path().join("docs/note.txt"));
    assert_eq!(
        std::fs::read(source_root.path().join("docs/note.txt")).unwrap(),
        EDITED_BYTES,
        "the source keeps the edit too"
    );
}

#[tokio::test]
async fn folder_upload_stamps_a_file_edited_after_listing_with_edited_bytes_and_mtime() {
    let local = tempfile::tempdir().unwrap();
    let docs = local.path().join("docs");
    write_file_at(&docs.join("note.txt"), b"listed", LISTED_MTIME);
    let (app, dest_root) = upload_app();
    let note = docs.join("note.txt");
    // `Total` is reported after the snapshot has listed the tree and before any file is copied.
    let progress = Progress::new(move |event| {
        if matches!(event, TransferEvent::Total { .. }) {
            write_file_at(&note, EDITED_BYTES, EDITED_MTIME);
        }
    });

    app.upload(&docs, "v1", Path::new("/"), None, false, Some(&progress))
        .await
        .unwrap();

    assert_file_copied_the_edit(&dest_root.path().join("docs/note.txt"));
}

#[tokio::test]
async fn folder_download_stamps_a_file_edited_after_listing_with_edited_bytes_and_mtime() {
    let source_root = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    let source = vault_with_note_edited_after_listing("docs", "v1", source_root.path());
    let app = single_vault_app(source);

    app.download("v1", Path::new("/docs"), target.path(), None, false, None)
        .await
        .unwrap();

    assert_file_copied_the_edit(&target.path().join("docs/note.txt"));
}

#[tokio::test]
async fn cross_vault_move_of_folder_copies_edit_after_listing_and_removes_source() {
    let source_root = tempfile::tempdir().unwrap();
    let dest_root = tempfile::tempdir().unwrap();
    let mut app = make_app(HashMap::from([
        (
            "source".to_string(),
            vault_with_note_edited_after_listing("docs", "source", source_root.path()),
        ),
        (
            "dest".to_string(),
            fs_vault("dest", dest_root.path().to_path_buf()),
        ),
    ]));

    app.mv(
        "docs".to_string(),
        "dest:/".to_string(),
        Some("source".to_string()),
    )
    .await
    .unwrap();

    assert_file_copied_the_edit(&dest_root.path().join("docs/note.txt"));
    assert!(
        !source_root.path().join("docs").exists(),
        "the source is removed because the refreshed metadata matches the copy"
    );
}

#[tokio::test]
async fn rename_fallback_stamps_a_folder_file_edited_after_listing() {
    let root = tempfile::tempdir().unwrap();
    let vault = vault_with_note_edited_after_listing("docs", "v1", root.path());
    let mut app = single_vault_app(vault);

    app.rename("docs".to_string(), "archive".to_string(), None)
        .await
        .unwrap();

    assert_file_copied_the_edit(&root.path().join("archive/note.txt"));
    assert!(!root.path().join("docs").exists());
}

/// An fs origin that runs an edit once after `fetch` has opened the file's stream, so the edit
/// lands after the copy's pre-copy refresh and must be kept in the source by a move.
struct EditOnFetchOrigin {
    inner: OriginFileSystem,
    root: PathBuf,
    file: String,
    edited: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl nimbus_vault::origin::Origin for EditOnFetchOrigin {
    async fn fetch(&self, id: &ObjectId) -> nimbus_vault::VaultResult<ByteStream> {
        let stream = self.inner.fetch(id).await?;
        if !self.edited.swap(true, std::sync::atomic::Ordering::SeqCst) {
            write_file_at(&self.root.join(&self.file), EDITED_BYTES, EDITED_MTIME);
        }
        Ok(stream)
    }
    async fn list(&self, id: &ObjectId) -> nimbus_vault::VaultResult<Vec<Object>> {
        self.inner.list(id).await
    }
    async fn get(&self, id: &ObjectId) -> nimbus_vault::VaultResult<Object> {
        self.inner.get(id).await
    }
    async fn put(
        &self,
        object: &mut Object,
        destination: &ObjectId,
    ) -> nimbus_vault::VaultResult<Object> {
        self.inner.put(object, destination).await
    }
    async fn send(&self, object: &Object, payload: ByteStream) -> nimbus_vault::VaultResult<()> {
        self.inner.send(object, payload).await
    }
    async fn delete(&self, id: &ObjectId) -> nimbus_vault::VaultResult<()> {
        self.inner.delete(id).await
    }
}

#[tokio::test]
async fn move_keeps_a_source_file_edited_once_its_fetch_started() {
    let source_root = tempfile::tempdir().unwrap();
    let dest_root = tempfile::tempdir().unwrap();
    let note = source_root.path().join("docs/note.txt");
    write_file_at(&note, b"listed", LISTED_MTIME);
    let origin = EditOnFetchOrigin {
        inner: OriginFileSystem::new(source_root.path().to_path_buf()),
        root: source_root.path().to_path_buf(),
        file: "docs/note.txt".to_string(),
        edited: std::sync::atomic::AtomicBool::new(false),
    };
    let source =
        Vault::from_parts("source".to_string(), Arc::new(origin), ObjectId::from("")).unwrap();
    let mut app = make_app(HashMap::from([
        ("source".to_string(), source),
        (
            "dest".to_string(),
            fs_vault("dest", dest_root.path().to_path_buf()),
        ),
    ]));

    let error = app
        .mv(
            "docs".to_string(),
            "dest:/".to_string(),
            Some("source".to_string()),
        )
        .await
        .unwrap_err();

    let message = error.to_string();
    assert!(
        message.contains(&Path::new("docs").join("note.txt").display().to_string()),
        "{message}"
    );
    assert!(message.contains("changed"), "{message}");
    assert_eq!(
        std::fs::read(&note).unwrap(),
        EDITED_BYTES,
        "the source edit is kept"
    );
}

#[tokio::test]
async fn a_listed_file_that_became_a_folder_fails_the_copy_cleanly() {
    let source_root = tempfile::tempdir().unwrap();
    let dest_root = tempfile::tempdir().unwrap();
    let note = source_root.path().join("docs/note.txt");
    write_file_at(&note, b"listed", LISTED_MTIME);
    let note_for_edit = note.clone();
    let origin = EditAfterListOrigin::new(source_root.path(), ObjectId::from("docs"), move || {
        std::fs::remove_file(&note_for_edit).unwrap();
        std::fs::create_dir(&note_for_edit).unwrap();
        std::fs::write(note_for_edit.join("inside.txt"), b"kept").unwrap();
    });
    let source =
        Vault::from_parts("source".to_string(), Arc::new(origin), ObjectId::from("")).unwrap();
    let mut app = make_app(HashMap::from([
        ("source".to_string(), source),
        (
            "dest".to_string(),
            fs_vault("dest", dest_root.path().to_path_buf()),
        ),
    ]));

    let error = app
        .cp(
            "docs".to_string(),
            "dest:/".to_string(),
            Some("source".to_string()),
        )
        .await
        .unwrap_err();

    let message = error.to_string();
    assert!(
        message.contains(&Path::new("docs").join("note.txt").display().to_string()),
        "{message}"
    );
    assert!(message.contains("now a directory"), "{message}");
    assert!(
        !dest_root.path().join("docs").exists(),
        "the partial destination must be cleaned up"
    );
    assert_eq!(
        std::fs::read(note.join("inside.txt")).unwrap(),
        b"kept",
        "the replacement folder is left untouched"
    );
}

/// A filesystem destination that checks an S3-multipart-style constraint: when `put`'s caller
/// stamped a `content_hash`, `send` refuses bytes whose SHA-256 differs from it. A stale hash
/// from the listing must not be sent beside new bytes.
struct HashCheckingOrigin {
    inner: OriginFileSystem,
}

#[async_trait::async_trait]
impl nimbus_vault::origin::Origin for HashCheckingOrigin {
    async fn fetch(&self, id: &ObjectId) -> nimbus_vault::VaultResult<ByteStream> {
        self.inner.fetch(id).await
    }
    async fn list(&self, id: &ObjectId) -> nimbus_vault::VaultResult<Vec<Object>> {
        self.inner.list(id).await
    }
    async fn get(&self, id: &ObjectId) -> nimbus_vault::VaultResult<Object> {
        self.inner.get(id).await
    }
    async fn put(
        &self,
        object: &mut Object,
        destination: &ObjectId,
    ) -> nimbus_vault::VaultResult<Object> {
        self.inner.put(object, destination).await
    }
    async fn send(
        &self,
        object: &Object,
        mut payload: ByteStream,
    ) -> nimbus_vault::VaultResult<()> {
        let mut hasher = nimbus_vault::content_hash::ContentHasher::new();
        let mut bytes = Vec::new();
        while let Some(chunk) = payload.next().await {
            let chunk = chunk?;
            hasher.update(&chunk);
            bytes.extend_from_slice(&chunk);
        }
        let actual = hasher.finish();
        if let Some(expected) = object.get_meta().and_then(|meta| meta.content_hash)
            && expected != actual
        {
            return Err(VaultError::OriginError(format!(
                "content hash mismatch: metadata says {expected}, payload hashes to {actual}"
            )));
        }
        let replay: ByteStream = Box::pin(futures::stream::once(async move {
            Ok(bytes::Bytes::from(bytes))
        }));
        self.inner.send(object, replay).await
    }
    async fn delete(&self, id: &ObjectId) -> nimbus_vault::VaultResult<()> {
        self.inner.delete(id).await
    }
}

#[tokio::test]
async fn folder_copy_to_an_s3_like_destination_copies_an_edited_multipart_size_file() {
    const MULTIPART_SIZE: usize = 5 * 1024 * 1024 + 1;

    let source_root = tempfile::tempdir().unwrap();
    let dest_root = tempfile::tempdir().unwrap();
    let note = source_root.path().join("docs/note.txt");
    write_file_at(&note, b"listed", LISTED_MTIME);
    let edited = vec![b'e'; MULTIPART_SIZE];
    let note_for_edit = note.clone();
    let origin = EditAfterListOrigin::new(source_root.path(), ObjectId::from("docs"), move || {
        write_file_at(&note_for_edit, &edited, EDITED_MTIME);
    });
    let source =
        Vault::from_parts("source".to_string(), Arc::new(origin), ObjectId::from("")).unwrap();
    let dest = Vault::from_parts(
        "dest".to_string(),
        Arc::new(HashCheckingOrigin {
            inner: OriginFileSystem::new(dest_root.path().to_path_buf()),
        }),
        ObjectId::from(""),
    )
    .unwrap();
    let mut app = make_app(HashMap::from([
        ("source".to_string(), source),
        ("dest".to_string(), dest),
    ]));

    app.cp(
        "docs".to_string(),
        "dest:/".to_string(),
        Some("source".to_string()),
    )
    .await
    .unwrap();

    let copied = dest_root.path().join("docs/note.txt");
    assert_eq!(
        std::fs::metadata(&copied).unwrap().len() as usize,
        MULTIPART_SIZE
    );
    assert_eq!(
        std::fs::metadata(&copied).unwrap().modified().unwrap(),
        std::time::UNIX_EPOCH + EDITED_MTIME
    );
}

/// Writes a vault config naming `name` with its filesystem root at `root`, creating `root`.
fn write_config_at(path: &Path, name: &str, root: &Path) {
    std::fs::create_dir_all(root).unwrap();
    std::fs::write(
        path,
        format!(
            "name = \"{name}\"\n\n[origin_config]\ntype = \"fs\"\nroot = '{}'\n",
            root.display()
        ),
    )
    .unwrap();
}

/// Replaces the open `LOCAL` registration with a fresh config rooted at `root`.
fn replace_local_vault(app: &mut App, config_path: &Path, root: &Path) {
    write_config_at(config_path, LOCAL_VAULT_NAME, root);
    app.new_vault(config_path.to_path_buf()).unwrap();
}

#[tokio::test]
async fn put_after_local_replacement_uses_the_new_root() {
    let dir = tempfile::tempdir().unwrap();
    let old_root = dir.path().join("old-local");
    let new_root = dir.path().join("new-local");
    let peer_root = dir.path().join("peer");
    std::fs::create_dir_all(&old_root).unwrap();
    std::fs::create_dir_all(&new_root).unwrap();
    std::fs::create_dir_all(&peer_root).unwrap();
    std::fs::write(old_root.join("same.txt"), b"OLD").unwrap();
    std::fs::write(new_root.join("same.txt"), b"NEW").unwrap();
    let mut app = App::with_vaults(
        dir.path().join("session.toml"),
        [
            fs_vault(LOCAL_VAULT_NAME, old_root.clone()),
            fs_vault("peer", peer_root.clone()),
        ],
    )
    .unwrap();
    replace_local_vault(&mut app, &dir.path().join("local.toml"), &new_root);

    let old_input = old_root.join("same.txt").to_string_lossy().into_owned();
    let error = app
        .put(old_input, Some("peer".into()), None)
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("outside the local vault"),
        "{error}"
    );
    assert!(!peer_root.join("same.txt").exists());

    let new_input = new_root.join("same.txt").to_string_lossy().into_owned();
    app.put(new_input, Some("peer".into()), None).await.unwrap();
    assert_eq!(std::fs::read(peer_root.join("same.txt")).unwrap(), b"NEW");
}

#[tokio::test]
async fn get_after_local_replacement_uses_the_new_root() {
    let dir = tempfile::tempdir().unwrap();
    let old_root = dir.path().join("old-local");
    let new_root = dir.path().join("new-local");
    let peer_root = dir.path().join("peer");
    std::fs::create_dir_all(&old_root).unwrap();
    std::fs::create_dir_all(&new_root).unwrap();
    std::fs::create_dir_all(&peer_root).unwrap();
    std::fs::write(peer_root.join("remote.txt"), b"REMOTE").unwrap();
    let mut app = App::with_vaults(
        dir.path().join("session.toml"),
        [
            fs_vault(LOCAL_VAULT_NAME, old_root.clone()),
            fs_vault("peer", peer_root),
        ],
    )
    .unwrap();
    replace_local_vault(&mut app, &dir.path().join("local.toml"), &new_root);

    let old_dest = old_root.join("out");
    std::fs::create_dir_all(&old_dest).unwrap();
    let error = app
        .get(
            "remote.txt".into(),
            Some("peer".into()),
            Some(old_dest.to_string_lossy().into_owned()),
        )
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("outside the local vault"),
        "{error}"
    );
    assert!(!old_dest.join("remote.txt").exists());

    let new_dest = new_root.join("out");
    std::fs::create_dir_all(&new_dest).unwrap();
    app.get(
        "remote.txt".into(),
        Some("peer".into()),
        Some(new_dest.to_string_lossy().into_owned()),
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read(new_dest.join("remote.txt")).unwrap(),
        b"REMOTE"
    );
    assert!(!old_dest.join("remote.txt").exists());
}

#[test]
fn local_vault_directory_after_local_replacement_uses_the_new_root() {
    let dir = tempfile::tempdir().unwrap();
    let old_root = dir.path().join("old-local");
    let new_root = dir.path().join("new-local");
    let new_sub = new_root.join("sub");
    std::fs::create_dir_all(&old_root).unwrap();
    std::fs::create_dir_all(&new_sub).unwrap();
    let mut app = App::with_vaults(
        dir.path().join("session.toml"),
        [fs_vault(LOCAL_VAULT_NAME, old_root.clone())],
    )
    .unwrap();
    replace_local_vault(&mut app, &dir.path().join("local.toml"), &new_root);

    assert_eq!(
        app.local_vault_directory(&new_sub).unwrap(),
        PathBuf::from("/sub")
    );
    let error = app.local_vault_directory(&old_root).unwrap_err();
    assert!(
        error.to_string().contains("outside the local vault"),
        "{error}"
    );
}

#[test]
fn removing_the_local_registration_clears_its_root() {
    let dir = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let app = App::with_vaults(
        dir.path().join("session.toml"),
        [fs_vault(LOCAL_VAULT_NAME, root.path().to_path_buf())],
    )
    .unwrap();
    assert!(app.local_vault_directory(root.path()).is_ok());
    app.shared.remove_vault(LOCAL_VAULT_NAME);
    assert!(app.local_vault_directory(root.path()).is_err());
}

#[tokio::test]
async fn startup_uses_a_saved_custom_local_config_root_over_cli_config() {
    let dir = tempfile::tempdir().unwrap();
    let cli_local = dir.path().join("cli-local");
    let custom_local = dir.path().join("custom-local");
    let peer_root = dir.path().join("peer");
    std::fs::create_dir_all(&cli_local).unwrap();
    std::fs::create_dir_all(&custom_local).unwrap();
    std::fs::create_dir_all(&peer_root).unwrap();
    std::fs::write(cli_local.join("same.txt"), b"CLI").unwrap();
    std::fs::write(custom_local.join("same.txt"), b"CUSTOM").unwrap();
    let local_cfg = dir.path().join("local.toml");
    let peer_cfg = dir.path().join("peer.toml");
    write_config_at(&local_cfg, LOCAL_VAULT_NAME, &custom_local);
    write_config_at(&peer_cfg, "peer", &peer_root);
    let cli_config = CliConfig {
        default_local_vault: true,
        local_vault_path: Some(cli_local.clone()),
    };
    let saved = SavedState {
        vault_configs: HashMap::from([
            (LOCAL_VAULT_NAME.to_string(), local_cfg),
            ("peer".to_string(), peer_cfg),
        ]),
        current_vault: None,
        cwd_path: None,
    };
    let mut app = App::from_state(
        cli_config,
        dir.path().join("session.toml"),
        saved,
        Vec::new(),
    )
    .unwrap();

    let cli_input = cli_local.join("same.txt").to_string_lossy().into_owned();
    let error = app
        .put(cli_input, Some("peer".into()), None)
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("outside the local vault"),
        "{error}"
    );
    assert!(!peer_root.join("same.txt").exists());

    let custom_input = custom_local.join("same.txt").to_string_lossy().into_owned();
    app.put(custom_input, Some("peer".into()), None)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(peer_root.join("same.txt")).unwrap(),
        b"CUSTOM"
    );
}

#[tokio::test]
async fn put_with_a_local_root_id_rejects_the_outer_file_and_uploads_the_inner_one() {
    let dir = tempfile::tempdir().unwrap();
    let local_root = dir.path().join("local");
    let peer_root = dir.path().join("peer");
    std::fs::create_dir_all(local_root.join("docs")).unwrap();
    std::fs::create_dir_all(&peer_root).unwrap();
    std::fs::write(local_root.join("other.txt"), b"OUTER").unwrap();
    std::fs::write(local_root.join("docs/other.txt"), b"INNER").unwrap();
    let local = Vault::from_parts(
        LOCAL_VAULT_NAME.to_string(),
        Arc::new(OriginFileSystem::new(local_root.clone())),
        ObjectId::from("/docs"),
    )
    .unwrap();
    let mut app = App::with_vaults(
        dir.path().join("session.toml"),
        [local, fs_vault("peer", peer_root.clone())],
    )
    .unwrap();

    let outer = local_root.join("other.txt").to_string_lossy().into_owned();
    let error = app.put(outer, Some("peer".into()), None).await.unwrap_err();
    assert!(
        error.to_string().contains("outside the local vault"),
        "{error}"
    );
    assert!(!peer_root.join("other.txt").exists());

    let inner = local_root
        .join("docs/other.txt")
        .to_string_lossy()
        .into_owned();
    app.put(inner, Some("peer".into()), None).await.unwrap();
    assert_eq!(
        std::fs::read(peer_root.join("other.txt")).unwrap(),
        b"INNER"
    );
}

#[tokio::test]
async fn get_with_a_local_root_id_rejects_the_outer_destination_and_writes_inside() {
    let dir = tempfile::tempdir().unwrap();
    let local_root = dir.path().join("local");
    let peer_root = dir.path().join("peer");
    std::fs::create_dir_all(local_root.join("docs")).unwrap();
    std::fs::create_dir_all(&peer_root).unwrap();
    std::fs::write(peer_root.join("remote.txt"), b"REMOTE").unwrap();
    let local = Vault::from_parts(
        LOCAL_VAULT_NAME.to_string(),
        Arc::new(OriginFileSystem::new(local_root.clone())),
        ObjectId::from("/docs"),
    )
    .unwrap();
    let mut app = App::with_vaults(
        dir.path().join("session.toml"),
        [local, fs_vault("peer", peer_root)],
    )
    .unwrap();

    let outer_dest = local_root.to_string_lossy().into_owned();
    let error = app
        .get("remote.txt".into(), Some("peer".into()), Some(outer_dest))
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("outside the local vault"),
        "{error}"
    );
    assert!(!local_root.join("remote.txt").exists());

    let inner_dest = local_root.join("docs").to_string_lossy().into_owned();
    app.get("remote.txt".into(), Some("peer".into()), Some(inner_dest))
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(local_root.join("docs/remote.txt")).unwrap(),
        b"REMOTE"
    );
}

#[tokio::test]
async fn a_nested_local_vault_uses_the_outer_root_id() {
    use nimbus_vault::origin::vault::OriginVault;

    let dir = tempfile::tempdir().unwrap();
    let local_root = dir.path().join("local");
    let peer_root = dir.path().join("peer");
    std::fs::create_dir_all(local_root.join("docs")).unwrap();
    std::fs::create_dir_all(&peer_root).unwrap();
    std::fs::write(local_root.join("other.txt"), b"OUTER").unwrap();
    std::fs::write(local_root.join("docs/other.txt"), b"INNER").unwrap();
    std::fs::write(peer_root.join("from-peer.txt"), b"FROM PEER").unwrap();
    let inner = fs_vault("inner", local_root.clone());
    let local = Vault::from_parts(
        LOCAL_VAULT_NAME.to_string(),
        Arc::new(OriginVault::new(Arc::new(inner))),
        ObjectId::from("/docs"),
    )
    .unwrap();
    let mut app = App::with_vaults(
        dir.path().join("session.toml"),
        [local, fs_vault("peer", peer_root)],
    )
    .unwrap();

    let outer = local_root.join("other.txt").to_string_lossy().into_owned();
    let error = app.put(outer, Some("peer".into()), None).await.unwrap_err();
    assert!(
        error.to_string().contains("outside the local vault"),
        "{error}"
    );
    let inner_path = local_root
        .join("docs/other.txt")
        .to_string_lossy()
        .into_owned();
    app.put(inner_path, Some("peer".into()), None)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(dir.path().join("peer/other.txt")).unwrap(),
        b"INNER"
    );

    let outer_dest = local_root.to_string_lossy().into_owned();
    let error = app
        .get(
            "from-peer.txt".into(),
            Some("peer".into()),
            Some(outer_dest),
        )
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("outside the local vault"),
        "{error}"
    );
    let inner_dest = local_root.join("docs").to_string_lossy().into_owned();
    app.get(
        "from-peer.txt".into(),
        Some("peer".into()),
        Some(inner_dest),
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read(local_root.join("docs/from-peer.txt")).unwrap(),
        b"FROM PEER"
    );
}

#[tokio::test]
async fn a_crypt_wrapped_local_vault_uses_the_outer_root_id() {
    use nimbus_vault::{crypt::CryptKey, origin::crypt::OriginCrypt};

    let dir = tempfile::tempdir().unwrap();
    let local_root = dir.path().join("local");
    let peer_root = dir.path().join("peer");
    std::fs::create_dir_all(local_root.join("docs")).unwrap();
    std::fs::create_dir_all(&peer_root).unwrap();
    std::fs::write(local_root.join("outer.txt"), b"OUTER").unwrap();
    let key = CryptKey::generate().unwrap();
    let local = Vault::from_parts(
        LOCAL_VAULT_NAME.to_string(),
        Arc::new(OriginCrypt::new(
            Box::new(OriginFileSystem::new(local_root.clone())),
            key,
        )),
        ObjectId::from("/docs"),
    )
    .unwrap();
    let root_id = local.get_id();
    let mut inner_file = Object::Leaf {
        name: "inner.txt".to_string(),
        id: ObjectId::from(""),
        meta: Metadata::new(),
    };
    let placed = local.put(&mut inner_file, &root_id).await.unwrap();
    let payload: ByteStream = Box::pin(futures::stream::once(async {
        Ok(Bytes::from_static(b"INNER"))
    }));
    local.send(&placed, payload).await.unwrap();
    let mut app = App::with_vaults(
        dir.path().join("session.toml"),
        [local, fs_vault("peer", peer_root.clone())],
    )
    .unwrap();

    let outer = local_root.join("outer.txt").to_string_lossy().into_owned();
    let error = app.put(outer, Some("peer".into()), None).await.unwrap_err();
    assert!(
        error.to_string().contains("outside the local vault"),
        "{error}"
    );
    assert!(!peer_root.join("outer.txt").exists());
    let inner = local_root
        .join("docs/inner.txt")
        .to_string_lossy()
        .into_owned();
    app.put(inner, Some("peer".into()), None).await.unwrap();
    assert_eq!(
        std::fs::read(peer_root.join("inner.txt")).unwrap(),
        b"INNER"
    );

    std::fs::write(peer_root.join("remote.txt"), b"REMOTE").unwrap();
    let outer_dest = local_root.to_string_lossy().into_owned();
    let error = app
        .get("remote.txt".into(), Some("peer".into()), Some(outer_dest))
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("outside the local vault"),
        "{error}"
    );
    assert!(!local_root.join("remote.txt").exists());
    let inner_dest = local_root.join("docs").to_string_lossy().into_owned();
    app.get("remote.txt".into(), Some("peer".into()), Some(inner_dest))
        .await
        .unwrap();
    let local_binding = app.bind(LOCAL_VAULT_NAME).unwrap();
    let bytes = app
        .handle()
        .read_file_at_most(&local_binding, Path::new("/remote.txt"), 128)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(bytes, b"REMOTE");
    assert!(!local_root.join("remote.txt").exists());
}

#[test]
fn a_local_vault_with_an_unsafe_root_id_reports_no_usable_root() {
    let dir = tempfile::tempdir().unwrap();
    let local_root = dir.path().join("local");
    std::fs::create_dir_all(&local_root).unwrap();
    let local = Vault::from_parts(
        LOCAL_VAULT_NAME.to_string(),
        Arc::new(OriginFileSystem::new(local_root.clone())),
        ObjectId::from("../escape"),
    )
    .unwrap();
    let app = App::with_vaults(dir.path().join("session.toml"), [local]).unwrap();

    let error = app
        .plan_put(
            local_root.join("file.txt").to_string_lossy().into_owned(),
            Some("peer".into()),
            None,
            false,
        )
        .unwrap_err();
    assert!(error.to_string().contains("folder root"), "{error}");
    let error = app.local_vault_directory(&local_root).unwrap_err();
    assert!(error.to_string().contains("folder root"), "{error}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlinked_local_root_is_canonicalised_for_put_get_and_directory_mapping() {
    let dir = tempfile::tempdir().unwrap();
    let real_root = dir.path().join("real");
    let link_root = dir.path().join("link");
    let peer_root = dir.path().join("peer");
    std::fs::create_dir_all(real_root.join("sub")).unwrap();
    std::fs::create_dir_all(&peer_root).unwrap();
    std::fs::write(real_root.join("note.txt"), b"NOTE").unwrap();
    std::os::unix::fs::symlink(&real_root, &link_root).unwrap();
    let local = Vault::from_parts(
        LOCAL_VAULT_NAME.to_string(),
        Arc::new(OriginFileSystem::new(link_root.clone())),
        ObjectId::from(""),
    )
    .unwrap();
    let mut app = App::with_vaults(
        dir.path().join("session.toml"),
        [local, fs_vault("peer", peer_root.clone())],
    )
    .unwrap();

    assert_eq!(
        app.local_vault_directory(&link_root.join("sub")).unwrap(),
        PathBuf::from("/sub")
    );
    let via_link = link_root.join("note.txt").to_string_lossy().into_owned();
    app.put(via_link, Some("peer".into()), None).await.unwrap();
    assert_eq!(std::fs::read(peer_root.join("note.txt")).unwrap(), b"NOTE");

    std::fs::write(peer_root.join("back.txt"), b"BACK").unwrap();
    let via_real = real_root.join("sub").to_string_lossy().into_owned();
    app.get("back.txt".into(), Some("peer".into()), Some(via_real))
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(real_root.join("sub/back.txt")).unwrap(),
        b"BACK"
    );
}

// --- cp / mv ---

#[tokio::test]
async fn cp_duplicates_object_within_same_vault() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"), b"data").unwrap();
    std::fs::create_dir_all(root.path().join("dir")).unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    app.cp(
        "a.txt".to_string(),
        "dir".to_string(),
        Some("v1".to_string()),
    )
    .await
    .unwrap();

    assert!(root.path().join("a.txt").exists());
    assert_eq!(
        std::fs::read(root.path().join("dir").join("a.txt")).unwrap(),
        b"data"
    );
}

#[tokio::test]
async fn mv_moves_object_and_deletes_source() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"), b"data").unwrap();
    std::fs::create_dir_all(root.path().join("dir")).unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    app.mv(
        "a.txt".to_string(),
        "dir".to_string(),
        Some("v1".to_string()),
    )
    .await
    .unwrap();

    assert!(!root.path().join("a.txt").exists());
    assert_eq!(
        std::fs::read(root.path().join("dir").join("a.txt")).unwrap(),
        b"data"
    );
}

#[tokio::test]
async fn cp_recursively_copies_directory_contents_within_same_vault() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("src/nested")).unwrap();
    std::fs::write(root.path().join("src/a.txt"), b"top-level").unwrap();
    std::fs::write(root.path().join("src/nested/b.txt"), b"nested").unwrap();
    std::fs::create_dir_all(root.path().join("dst")).unwrap();

    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    app.cp("src".to_string(), "dst".to_string(), Some("v1".to_string()))
        .await
        .unwrap();

    // source subtree is untouched
    assert!(root.path().join("src/a.txt").exists());
    assert!(root.path().join("src/nested/b.txt").exists());
    // destination got a full recursive copy, not just an empty stub directory
    assert_eq!(
        std::fs::read(root.path().join("dst/src/a.txt")).unwrap(),
        b"top-level"
    );
    assert_eq!(
        std::fs::read(root.path().join("dst/src/nested/b.txt")).unwrap(),
        b"nested"
    );
}

#[tokio::test]
async fn cp_copies_object_between_two_vaults_with_the_same_origin_type() {
    let source_root = tempfile::tempdir().unwrap();
    std::fs::write(source_root.path().join("a.txt"), b"data").unwrap();
    let dest_root = tempfile::tempdir().unwrap();

    let mut vaults = HashMap::new();
    vaults.insert(
        "source".to_string(),
        fs_vault("source", source_root.path().to_path_buf()),
    );
    vaults.insert(
        "dest".to_string(),
        fs_vault("dest", dest_root.path().to_path_buf()),
    );
    let mut app = make_app(vaults);

    app.cp(
        "a.txt".to_string(),
        "dest:/".to_string(),
        Some("source".to_string()),
    )
    .await
    .unwrap();

    // source is untouched, destination's own origin (a different directory) got the file
    assert!(source_root.path().join("a.txt").exists());
    assert_eq!(
        std::fs::read(dest_root.path().join("a.txt")).unwrap(),
        b"data"
    );
}

#[tokio::test]
async fn mv_moves_directory_between_two_vaults_with_the_same_origin_type() {
    let source_root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(source_root.path().join("dir/nested")).unwrap();
    std::fs::write(source_root.path().join("dir/a.txt"), b"top-level").unwrap();
    std::fs::write(source_root.path().join("dir/nested/b.txt"), b"nested").unwrap();
    let dest_root = tempfile::tempdir().unwrap();

    let mut vaults = HashMap::new();
    vaults.insert(
        "source".to_string(),
        fs_vault("source", source_root.path().to_path_buf()),
    );
    vaults.insert(
        "dest".to_string(),
        fs_vault("dest", dest_root.path().to_path_buf()),
    );
    let mut app = make_app(vaults);

    app.mv(
        "dir".to_string(),
        "dest:/".to_string(),
        Some("source".to_string()),
    )
    .await
    .unwrap();

    // source's whole subtree is gone (recursive delete), destination has the full tree
    assert!(!source_root.path().join("dir").exists());
    assert_eq!(
        std::fs::read(dest_root.path().join("dir/a.txt")).unwrap(),
        b"top-level"
    );
    assert_eq!(
        std::fs::read(dest_root.path().join("dir/nested/b.txt")).unwrap(),
        b"nested"
    );
}

#[tokio::test]
async fn cp_copies_directory_between_vaults_with_different_origin_types() {
    use nimbus_vault::origin::vault::OriginVault;

    // "source": a plain fs-backed vault.
    let source_root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(source_root.path().join("dir/nested")).unwrap();
    std::fs::write(source_root.path().join("dir/a.txt"), b"top-level").unwrap();
    std::fs::write(source_root.path().join("dir/nested/b.txt"), b"nested").unwrap();

    // "dest": backed by `OriginVault`, wrapping a *second* fs-backed vault — a genuinely
    // different `Origin` implementation than `OriginFileSystem`, even though it bottoms out
    // on disk too.
    let inner_root = tempfile::tempdir().unwrap();
    let inner_vault = Arc::new(fs_vault("inner", inner_root.path().to_path_buf()));
    let dest_origin = OriginVault::new(inner_vault);
    let dest_vault = Vault::from_parts(
        "dest".to_string(),
        Arc::new(dest_origin),
        ObjectId::from(""),
    )
    .unwrap();

    let mut vaults = HashMap::new();
    vaults.insert(
        "source".to_string(),
        fs_vault("source", source_root.path().to_path_buf()),
    );
    vaults.insert("dest".to_string(), dest_vault);
    let mut app = make_app(vaults);

    app.cp(
        "dir".to_string(),
        "dest:/".to_string(),
        Some("source".to_string()),
    )
    .await
    .unwrap();

    // the copy landed on the *inner* fs vault's real directory, proving it went through
    // `OriginVault` -> the wrapped vault -> its own `OriginFileSystem`, not some in-memory shim
    assert_eq!(
        std::fs::read(inner_root.path().join("dir/a.txt")).unwrap(),
        b"top-level"
    );
    assert_eq!(
        std::fs::read(inner_root.path().join("dir/nested/b.txt")).unwrap(),
        b"nested"
    );
}

// --- vault:path spec parsing ---

#[test]
fn split_vault_spec_recognises_a_known_vault_prefix() {
    let root = tempfile::tempdir().unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let app = make_app(vaults);

    assert_eq!(
        app.split_vault_spec("v1:/docs"),
        (Some("v1".to_string()), "/docs".to_string())
    );
    assert_eq!(
        app.split_vault_spec("v1:"),
        (Some("v1".to_string()), String::new())
    );
}

#[test]
fn split_vault_spec_leaves_unqualified_and_unknown_prefixes_as_paths() {
    let root = tempfile::tempdir().unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let app = make_app(vaults);

    // a plain relative path
    assert_eq!(
        app.split_vault_spec("docs/notes.txt"),
        (None, "docs/notes.txt".to_string())
    );
    // a colon that isn't a known vault stays part of the object's name
    assert_eq!(
        app.split_vault_spec("weird:name.txt"),
        (None, "weird:name.txt".to_string())
    );
}

#[test]
fn resolve_spec_qualified_resolves_from_that_vaults_root_not_the_current_cwd() {
    let root = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    vaults.insert("v2".to_string(), fs_vault("v2", other.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();
    app.cwd_path = PathBuf::from("/deep/nested");

    // qualified: ignores v1's cwd entirely, resolves from v2's root
    let (vault, path) = app.resolve_spec("v2:/inbox", None).unwrap();
    assert_eq!(vault.name(), "v2");
    assert_eq!(path, PathBuf::from("/inbox"));

    // unqualified: still relative to the current vault's cwd
    let (vault, path) = app.resolve_spec("sub", None).unwrap();
    assert_eq!(vault.name(), "v1");
    assert_eq!(path, PathBuf::from("/deep/nested/sub"));
}

#[tokio::test]
async fn cp_a_directory_into_its_own_subtree_is_rejected() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("dir/sub")).unwrap();
    std::fs::write(root.path().join("dir/a.txt"), b"data").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    let result = app.cp("dir".to_string(), "dir/sub".to_string(), None).await;
    assert!(result.is_err());
    // the source survived rather than being recursed into forever / half-copied
    assert_eq!(
        std::fs::read(root.path().join("dir/a.txt")).unwrap(),
        b"data"
    );
}

#[tokio::test]
async fn cp_an_object_onto_its_own_parent_directory_is_rejected() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"), b"data").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    // `put` truncates before `send` writes, so without the guard this would empty a.txt
    let result = app.cp("a.txt".to_string(), ".".to_string(), None).await;
    assert!(result.is_err());
    assert_eq!(std::fs::read(root.path().join("a.txt")).unwrap(), b"data");
}

// --- write_object_bytes ---

#[tokio::test]
async fn write_object_bytes_round_trips_through_the_origin() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"), b"original").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    let id = app.list_cwd().await.unwrap()[0].get_id();
    assert_eq!(
        app.fetch_object_bytes(id.clone()).await.unwrap(),
        b"original"
    );

    app.write_object_bytes(id.clone(), b"edited elsewhere".to_vec())
        .await
        .unwrap();

    // landed on the real origin, not just the in-memory cache
    assert_eq!(
        std::fs::read(root.path().join("a.txt")).unwrap(),
        b"edited elsewhere"
    );
    assert_eq!(
        app.fetch_object_bytes(id).await.unwrap(),
        b"edited elsewhere"
    );
}

// --- mkdir ---

#[tokio::test]
async fn mkdir_creates_a_directory_relative_to_the_cwd() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("parent")).unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();
    app.cd(Some("parent".to_string())).await.unwrap();

    app.mkdir("child".to_string(), None).await.unwrap();
    assert!(root.path().join("parent/child").is_dir());
}

#[tokio::test]
async fn mkdir_into_another_vault_via_a_qualified_spec() {
    let root = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    vaults.insert("v2".to_string(), fs_vault("v2", other.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    app.mkdir("v2:/inbox".to_string(), None).await.unwrap();
    assert!(other.path().join("inbox").is_dir());
    assert!(!root.path().join("inbox").exists());
}

#[tokio::test]
async fn mkdir_refuses_to_clobber_an_existing_entry() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("taken"), b"data").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    assert!(app.mkdir("taken".to_string(), None).await.is_err());
    // the existing file is untouched, not replaced by a directory
    assert_eq!(std::fs::read(root.path().join("taken")).unwrap(), b"data");
}

// --- rename ---

#[tokio::test]
async fn rename_renames_a_file_in_place() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("before.txt"), b"data").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    app.rename("before.txt".to_string(), "after.txt".to_string(), None)
        .await
        .unwrap();

    assert!(!root.path().join("before.txt").exists());
    assert_eq!(
        std::fs::read(root.path().join("after.txt")).unwrap(),
        b"data"
    );
}

#[tokio::test]
async fn rename_a_directory_keeps_its_contents_and_their_names() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("before/sub")).unwrap();
    std::fs::write(root.path().join("before/top.txt"), b"top").unwrap();
    std::fs::write(root.path().join("before/sub/nested.txt"), b"nested").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    app.rename("before".to_string(), "after".to_string(), None)
        .await
        .unwrap();

    assert!(!root.path().join("before").exists());
    // only the top level is renamed — descendants keep their own names
    assert_eq!(
        std::fs::read(root.path().join("after/top.txt")).unwrap(),
        b"top"
    );
    assert_eq!(
        std::fs::read(root.path().join("after/sub/nested.txt")).unwrap(),
        b"nested"
    );
}

#[tokio::test]
async fn rename_stays_in_the_objects_own_directory() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("dir")).unwrap();
    std::fs::write(root.path().join("dir/a.txt"), b"data").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();
    app.cd(Some("dir".to_string())).await.unwrap();

    app.rename("a.txt".to_string(), "b.txt".to_string(), None)
        .await
        .unwrap();

    assert_eq!(
        std::fs::read(root.path().join("dir/b.txt")).unwrap(),
        b"data"
    );
    assert!(!root.path().join("b.txt").exists());
}

#[tokio::test]
async fn rename_refuses_to_overwrite_an_existing_name() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"), b"a-data").unwrap();
    std::fs::write(root.path().join("b.txt"), b"b-data").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    assert!(
        app.rename("a.txt".to_string(), "b.txt".to_string(), None)
            .await
            .is_err()
    );
    // both survive intact — no truncation of the victim, no loss of the source
    assert_eq!(std::fs::read(root.path().join("a.txt")).unwrap(), b"a-data");
    assert_eq!(std::fs::read(root.path().join("b.txt")).unwrap(), b"b-data");
}

#[tokio::test]
async fn rename_without_native_rename_refuses_an_existing_target() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"), b"a-data").unwrap();
    std::fs::write(root.path().join("b.txt"), b"b-data").unwrap();
    let mut app = single_vault_app(no_rename_vault("v1", root.path().to_path_buf(), None));
    let error = app
        .rename("a.txt".to_string(), "b.txt".to_string(), None)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("already exists"), "{error}");
    assert_eq!(std::fs::read(root.path().join("a.txt")).unwrap(), b"a-data");
    assert_eq!(std::fs::read(root.path().join("b.txt")).unwrap(), b"b-data");
}

#[tokio::test]
async fn rename_to_the_same_name_is_still_refused() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"), b"data").unwrap();
    let mut app = single_vault_app(fs_vault("v1", root.path().to_path_buf()));
    let error = app
        .rename("a.txt".to_string(), "a.txt".to_string(), None)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("already exists"), "{error}");
    assert_eq!(std::fs::read(root.path().join("a.txt")).unwrap(), b"data");
}

#[tokio::test]
async fn rename_can_change_only_the_case_of_a_name() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("notes.txt"), b"data").unwrap();
    let mut app = single_vault_app(fs_vault("v1", root.path().to_path_buf()));
    app.rename("notes.txt".to_string(), "Notes.txt".to_string(), None)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(root.path().join("Notes.txt")).unwrap(),
        b"data"
    );
    // The entry on disk now has the new spelling; the old one is gone on a case-sensitive
    // filesystem and is the same entry on a case-insensitive one.
    // Ignore the fs origin's hidden content-hash sidecar cache (`.nimbus-hash.<name>`); the
    // vault object itself must appear only under the new spelling.
    let names: Vec<String> = std::fs::read_dir(root.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| !name.starts_with(".nimbus-hash."))
        .collect();
    assert_eq!(names, ["Notes.txt"]);
}

#[tokio::test]
async fn rename_rejects_names_that_would_move_the_object() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"), b"data").unwrap();
    std::fs::create_dir_all(root.path().join("dir")).unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    // a rename takes a name, not a path — use `mv` to relocate
    assert!(
        app.rename("a.txt".to_string(), "dir/a.txt".to_string(), None)
            .await
            .is_err()
    );
    assert!(
        app.rename("a.txt".to_string(), String::new(), None)
            .await
            .is_err()
    );
    assert!(root.path().join("a.txt").exists());
}

// --- cp/mv to a new name ---

#[tokio::test]
async fn cp_to_a_nonexistent_path_copies_under_that_new_name() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"), b"data").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    app.cp("a.txt".to_string(), "copy.txt".to_string(), None)
        .await
        .unwrap();

    assert_eq!(std::fs::read(root.path().join("a.txt")).unwrap(), b"data");
    assert_eq!(
        std::fs::read(root.path().join("copy.txt")).unwrap(),
        b"data"
    );
}

#[tokio::test]
async fn cp_to_a_new_name_in_another_directory() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("docs")).unwrap();
    std::fs::write(root.path().join("a.txt"), b"data").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    app.cp("a.txt".to_string(), "docs/renamed.txt".to_string(), None)
        .await
        .unwrap();

    assert_eq!(
        std::fs::read(root.path().join("docs/renamed.txt")).unwrap(),
        b"data"
    );
}

#[tokio::test]
async fn cp_to_a_new_name_across_vaults() {
    let root1 = tempfile::tempdir().unwrap();
    let root2 = tempfile::tempdir().unwrap();
    std::fs::write(root1.path().join("a.txt"), b"data").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root1.path().to_path_buf()));
    vaults.insert("v2".to_string(), fs_vault("v2", root2.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    app.cp("a.txt".to_string(), "v2:/landed.txt".to_string(), None)
        .await
        .unwrap();

    assert_eq!(
        std::fs::read(root2.path().join("landed.txt")).unwrap(),
        b"data"
    );
}

#[tokio::test]
async fn cp_a_directory_to_a_new_name_keeps_its_contents() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("docs/nested")).unwrap();
    std::fs::write(root.path().join("docs/a.txt"), b"one").unwrap();
    std::fs::write(root.path().join("docs/nested/b.txt"), b"two").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    app.cp("docs".to_string(), "archive".to_string(), None)
        .await
        .unwrap();

    // only the top level is renamed; descendants keep their own names
    assert_eq!(
        std::fs::read(root.path().join("archive/a.txt")).unwrap(),
        b"one"
    );
    assert_eq!(
        std::fs::read(root.path().join("archive/nested/b.txt")).unwrap(),
        b"two"
    );
    assert!(root.path().join("docs/a.txt").exists());
}

#[tokio::test]
async fn mv_to_a_new_name_renames_and_removes_the_source() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"), b"data").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    app.mv("a.txt".to_string(), "b.txt".to_string(), None)
        .await
        .unwrap();

    assert!(!root.path().join("a.txt").exists());
    assert_eq!(std::fs::read(root.path().join("b.txt")).unwrap(), b"data");
}

#[tokio::test]
async fn cp_onto_an_existing_file_is_rejected() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"), b"source").unwrap();
    std::fs::write(root.path().join("b.txt"), b"precious").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    // `put` truncates, so overwriting would destroy b.txt before anything was copied.
    assert!(
        app.cp("a.txt".to_string(), "b.txt".to_string(), None)
            .await
            .is_err()
    );
    assert_eq!(
        std::fs::read(root.path().join("b.txt")).unwrap(),
        b"precious"
    );
}

#[tokio::test]
async fn cp_to_a_new_name_under_a_missing_parent_is_rejected() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"), b"data").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    assert!(
        app.cp("a.txt".to_string(), "nope/b.txt".to_string(), None)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn cp_a_directory_onto_itself_is_rejected() {
    // The TUI reaches this by yanking a directory, descending into it, and pasting: source and
    // destination resolve to the same path, and `deep_copy` would recurse into the copy it just
    // made until the filesystem gave out.
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("inbox")).unwrap();
    std::fs::write(root.path().join("inbox/a.txt"), b"data").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    assert!(
        app.cp("/inbox".to_string(), "/inbox".to_string(), None)
            .await
            .is_err()
    );
    assert!(!root.path().join("inbox/inbox").exists());
}

#[tokio::test]
async fn cp_to_a_sibling_name_sharing_a_prefix_is_allowed() {
    // `starts_with` is component-wise, so a name that merely shares a textual prefix with the
    // source must not trip the into-itself guard.
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"), b"data").unwrap();
    std::fs::create_dir_all(root.path().join("docs")).unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    app.cp("a.txt".to_string(), "a.txt.bak".to_string(), None)
        .await
        .unwrap();
    app.cp("docs".to_string(), "docs2".to_string(), None)
        .await
        .unwrap();

    assert!(root.path().join("a.txt.bak").is_file());
    assert!(root.path().join("docs2").is_dir());
}

// --- touch ---

#[tokio::test]
async fn touch_creates_an_empty_file() {
    let root = tempfile::tempdir().unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    app.touch("new.txt".to_string(), None).await.unwrap();
    let created = root.path().join("new.txt");
    assert!(created.is_file());
    assert!(std::fs::read(&created).unwrap().is_empty());
}

#[tokio::test]
async fn touch_refuses_to_truncate_an_existing_file() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"), b"precious").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    assert!(app.touch("a.txt".to_string(), None).await.is_err());
    assert_eq!(
        std::fs::read(root.path().join("a.txt")).unwrap(),
        b"precious"
    );
}

#[tokio::test]
async fn touch_creates_into_another_vault_via_a_vault_prefix() {
    let root1 = tempfile::tempdir().unwrap();
    let root2 = tempfile::tempdir().unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root1.path().to_path_buf()));
    vaults.insert("v2".to_string(), fs_vault("v2", root2.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    app.touch("v2:/made.txt".to_string(), None).await.unwrap();
    assert!(root2.path().join("made.txt").is_file());
    assert!(!root1.path().join("made.txt").exists());
}

// --- forget_vault ---

#[test]
fn forget_vault_drops_it_from_the_registry_without_touching_its_data() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"), b"data").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);

    app.forget_vault("v1".to_string()).unwrap();
    assert!(!app.handle().has_vault("v1"));
    assert!(root.path().join("a.txt").exists());
}

#[test]
fn forget_vault_clears_the_cwd_when_it_was_the_current_vault() {
    let root = tempfile::tempdir().unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    app.forget_vault("v1".to_string()).unwrap();
    assert_eq!(app.current_vault, None);
    assert_eq!(app.cwd_path, PathBuf::from("/"));
}

#[test]
fn forget_vault_refuses_the_local_vault_and_unknown_names() {
    let root = tempfile::tempdir().unwrap();
    let mut vaults = HashMap::new();
    vaults.insert(
        LOCAL_VAULT_NAME.to_string(),
        fs_vault(LOCAL_VAULT_NAME, root.path().to_path_buf()),
    );
    let mut app = make_app(vaults);

    assert!(app.forget_vault(LOCAL_VAULT_NAME.to_string()).is_err());
    assert!(app.handle().has_vault(LOCAL_VAULT_NAME));
    assert!(app.forget_vault("nope".to_string()).is_err());
}

#[test]
fn forget_vault_works_on_one_that_is_registered_but_could_not_be_opened() {
    // How you get rid of a vault whose config no longer builds — it never made it into
    // `vaults`, only into the registry.
    let mut app = make_app(HashMap::new());
    app.vault_configs
        .insert("broken".to_string(), PathBuf::from("/nonexistent/v.toml"));

    app.forget_vault("broken".to_string()).unwrap();

    assert!(!app.vault_configs.contains_key("broken"));
}

// --- opening the registry ---

#[test]
fn a_vault_whose_config_does_not_build_is_skipped_but_stays_registered() {
    // Its config may only be unbuildable *right now* — an `[origin_config.auth] token_env`
    // that isn't exported in this shell. Dropping the registry entry would have the next
    // `save` unregister the vault for good over that.
    let dir = tempfile::tempdir().unwrap();
    let good_config = dir.path().join("good.toml");
    std::fs::write(
        &good_config,
        format!(
            "name = \"good\"\n\n[origin_config]\ntype = \"fs\"\nroot = '{}'\n",
            dir.path().display()
        ),
    )
    .unwrap();

    let registry = HashMap::from([
        ("good".to_string(), good_config),
        ("broken".to_string(), dir.path().join("missing.toml")),
    ]);

    let mut warnings = Vec::new();
    let vaults = App::open_vaults(&registry, &mut warnings);
    // Collected for the frontend to show, not printed: a TUI would paint over a printed line.
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("'broken'") && warnings[0].contains("can't be opened"));

    assert!(vaults.contains_key("good"));
    assert!(!vaults.contains_key("broken"));
    // The registry is borrowed, so what `save` writes still has both.
    assert!(registry.contains_key("broken"));
}

#[test]
fn save_keeps_a_registered_vault_that_could_not_be_opened() {
    let mut app = make_app(HashMap::new());
    app.vault_configs
        .insert("broken".to_string(), PathBuf::from("/nonexistent/v.toml"));

    app.save().unwrap();

    let written: SavedState =
        toml::from_str(&std::fs::read_to_string(&app.state_path).unwrap()).unwrap();
    assert!(written.vault_configs.contains_key("broken"));
}

// --- delete ---

#[tokio::test]
async fn delete_removes_empty_directory_without_force() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("dir")).unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    app.delete("dir".to_string(), Some("v1".to_string()), false)
        .await
        .unwrap();
    assert!(!root.path().join("dir").exists());
}

#[tokio::test]
async fn delete_non_empty_directory_without_force_errors() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("dir")).unwrap();
    std::fs::write(root.path().join("dir").join("a.txt"), b"data").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    let result = app
        .delete("dir".to_string(), Some("v1".to_string()), false)
        .await;
    assert!(result.is_err());
    assert!(root.path().join("dir").exists());
}

#[tokio::test]
async fn delete_non_empty_directory_with_force_succeeds() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("dir")).unwrap();
    std::fs::write(root.path().join("dir").join("a.txt"), b"data").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    app.delete("dir".to_string(), Some("v1".to_string()), true)
        .await
        .unwrap();
    assert!(!root.path().join("dir").exists());
}

#[tokio::test]
async fn delete_removes_a_file_without_force() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"), b"data").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    // A leaf has no children to be "not empty" — the emptiness guard must not apply to it.
    app.delete("a.txt".to_string(), None, false).await.unwrap();
    assert!(!root.path().join("a.txt").exists());
}

#[tokio::test]
async fn delete_resolves_a_file_relative_to_the_cwd() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("dir")).unwrap();
    std::fs::write(root.path().join("dir").join("a.txt"), b"data").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();
    app.cd(Some("dir".to_string())).await.unwrap();

    app.delete("a.txt".to_string(), None, false).await.unwrap();
    assert!(!root.path().join("dir").join("a.txt").exists());
    assert!(root.path().join("dir").exists());
}

#[tokio::test]
async fn delete_targets_another_vault_via_a_vault_prefix() {
    let root1 = tempfile::tempdir().unwrap();
    let root2 = tempfile::tempdir().unwrap();
    std::fs::write(root1.path().join("a.txt"), b"keep").unwrap();
    std::fs::write(root2.path().join("a.txt"), b"drop").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root1.path().to_path_buf()));
    vaults.insert("v2".to_string(), fs_vault("v2", root2.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    app.delete("v2:/a.txt".to_string(), None, false)
        .await
        .unwrap();
    assert!(!root2.path().join("a.txt").exists());
    assert!(root1.path().join("a.txt").exists());
}

#[tokio::test]
async fn delete_of_the_vault_root_is_rejected() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"), b"data").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    assert!(app.delete("/".to_string(), None, true).await.is_err());
    assert!(root.path().join("a.txt").exists());
}

#[tokio::test]
async fn delete_of_a_missing_object_errors() {
    let root = tempfile::tempdir().unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    assert!(
        app.delete("nope.txt".to_string(), None, false)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn confirmed_file_delete_refuses_a_nonempty_folder_that_replaced_the_file() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("item"), b"was a file").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();
    let binding = app.handle().bind("v1").unwrap();

    // After the user confirmed deleting a file, the path became a non-empty folder.
    std::fs::remove_file(root.path().join("item")).unwrap();
    std::fs::create_dir(root.path().join("item")).unwrap();
    std::fs::write(root.path().join("item/keep.txt"), b"keep me").unwrap();

    let error = app
        .handle()
        .delete_confirmed(&binding, Path::new("/item"), ConfirmedKind::File, None)
        .await
        .unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("was a file when you confirmed deleting it and is now a folder"),
        "{message}"
    );
    assert!(message.contains("nothing was deleted"), "{message}");
    assert!(root.path().join("item").is_dir());
    assert_eq!(
        std::fs::read(root.path().join("item/keep.txt")).unwrap(),
        b"keep me"
    );
}

/// An empty folder is the swap the old emptiness guard could never have caught on its own:
/// nothing recursive is needed to remove it, so only the kind check stops it.
#[tokio::test]
async fn confirmed_file_delete_refuses_an_empty_folder_that_replaced_the_file() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("item"), b"was a file").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();
    let binding = app.handle().bind("v1").unwrap();

    std::fs::remove_file(root.path().join("item")).unwrap();
    std::fs::create_dir(root.path().join("item")).unwrap();

    let error = app
        .handle()
        .delete_confirmed(&binding, Path::new("/item"), ConfirmedKind::File, None)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("is now a folder"), "{error}");
    assert!(root.path().join("item").is_dir());
}

/// `force` alone decides recursion, even on a hand-built operation that also carries an
/// expected kind: a folder expectation without `force` still refuses a non-empty folder.
#[tokio::test]
async fn a_confirmed_folder_operation_without_force_refuses_a_nonempty_folder() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("item")).unwrap();
    std::fs::write(root.path().join("item/keep.txt"), b"keep me").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();
    let operation = JobOperation::Delete {
        vault: app.handle().bind("v1").unwrap(),
        path: PathBuf::from("/item"),
        force: false,
        expect: Some(ConfirmedKind::Folder),
    };

    let error = app
        .handle()
        .execute_job_operation(&operation, None)
        .await
        .err()
        .expect("a non-empty folder without force must be refused");
    assert!(error.to_string().contains("is not empty"), "{error}");
    assert!(root.path().join("item/keep.txt").exists());
}

#[tokio::test]
async fn confirmed_folder_delete_refuses_a_file_that_replaced_the_folder() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("item")).unwrap();
    std::fs::write(root.path().join("item/old.txt"), b"old").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();
    let binding = app.handle().bind("v1").unwrap();

    // After the user confirmed deleting a folder, the path became a file.
    std::fs::remove_dir_all(root.path().join("item")).unwrap();
    std::fs::write(root.path().join("item"), b"now a file").unwrap();

    let error = app
        .handle()
        .delete_confirmed(&binding, Path::new("/item"), ConfirmedKind::Folder, None)
        .await
        .unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("was a folder when you confirmed deleting it and is now a file"),
        "{message}"
    );
    assert!(message.contains("nothing was deleted"), "{message}");
    assert_eq!(
        std::fs::read(root.path().join("item")).unwrap(),
        b"now a file"
    );
}

#[tokio::test]
async fn confirmed_folder_delete_still_removes_a_nonempty_folder() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("dir")).unwrap();
    std::fs::write(root.path().join("dir/a.txt"), b"data").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    let operation = app
        .plan_confirmed_delete("dir".to_string(), None, ConfirmedKind::Folder)
        .unwrap();
    match &operation {
        JobOperation::Delete { force, expect, .. } => {
            assert!(
                *force,
                "a confirmed folder delete asks for recursive removal"
            );
            assert_eq!(*expect, Some(ConfirmedKind::Folder));
        }
        other => panic!("expected a delete operation, got {other:?}"),
    }
    app.handle()
        .execute_job_operation(&operation, None)
        .await
        .unwrap();
    assert!(!root.path().join("dir").exists());
}

#[tokio::test]
async fn confirmed_file_delete_removes_a_file() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"), b"data").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();
    let binding = app.handle().bind("v1").unwrap();

    app.handle()
        .delete_confirmed(&binding, Path::new("/a.txt"), ConfirmedKind::File, None)
        .await
        .unwrap();
    assert!(!root.path().join("a.txt").exists());
}

// --- push / pull ---

#[tokio::test]
async fn push_syncs_local_vault_contents_into_target_vault() {
    let local_root = tempfile::tempdir().unwrap();
    std::fs::write(local_root.path().join("a.txt"), b"local-data").unwrap();
    let target_root = tempfile::tempdir().unwrap();

    let mut vaults = HashMap::new();
    vaults.insert(
        LOCAL_VAULT_NAME.to_string(),
        fs_vault(LOCAL_VAULT_NAME, local_root.path().to_path_buf()),
    );
    vaults.insert(
        "v1".to_string(),
        fs_vault("v1", target_root.path().to_path_buf()),
    );
    let mut app = make_app(vaults);

    app.push(Some("v1".to_string())).await.unwrap();

    assert_eq!(
        std::fs::read(target_root.path().join("a.txt")).unwrap(),
        b"local-data"
    );
}

#[tokio::test]
async fn pull_syncs_source_vault_contents_into_local_vault() {
    let source_root = tempfile::tempdir().unwrap();
    std::fs::write(source_root.path().join("a.txt"), b"remote-data").unwrap();
    let local_root = tempfile::tempdir().unwrap();

    let mut vaults = HashMap::new();
    vaults.insert(
        "v1".to_string(),
        fs_vault("v1", source_root.path().to_path_buf()),
    );
    vaults.insert(
        LOCAL_VAULT_NAME.to_string(),
        fs_vault(LOCAL_VAULT_NAME, local_root.path().to_path_buf()),
    );
    let mut app = make_app(vaults);

    app.pull(Some("v1".to_string())).await.unwrap();

    assert_eq!(
        std::fs::read(local_root.path().join("a.txt")).unwrap(),
        b"remote-data"
    );
}

#[test]
fn the_local_vault_name_is_the_fixed_local_side_of_a_sync() {
    let mut vaults = HashMap::new();
    for name in ["LOCAL", "Alpha", "beta"] {
        vaults.insert(
            name.to_string(),
            fs_vault(name, tempfile::tempdir().unwrap().path().to_path_buf()),
        );
    }
    let app = make_app(vaults);

    assert_eq!(App::local_vault_name(), LOCAL_VAULT_NAME);
    assert_eq!(
        app.vault_names(),
        vec!["Alpha".to_string(), "LOCAL".to_string(), "beta".to_string()]
    );
}

// --- cd_completions ---

#[tokio::test]
async fn cd_completions_with_no_vault_selected_lists_matching_vault_names() {
    let root1 = tempfile::tempdir().unwrap();
    let root2 = tempfile::tempdir().unwrap();
    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root1.path().to_path_buf()));
    vaults.insert("v2".to_string(), fs_vault("v2", root2.path().to_path_buf()));
    let app = make_app(vaults);

    let mut candidates = app.cd_completions("v").await;
    candidates.sort();
    assert_eq!(candidates, vec!["v1".to_string(), "v2".to_string()]);

    assert!(app.cd_completions("zz").await.is_empty());
}

#[tokio::test]
async fn cd_completions_lists_subdirectories_of_current_directory() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("docs")).unwrap();
    std::fs::create_dir(root.path().join("downloads")).unwrap();
    std::fs::write(root.path().join("notes.txt"), b"hi").unwrap();

    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    let mut candidates = app.cd_completions("do").await;
    candidates.sort();
    assert_eq!(
        candidates,
        vec!["docs".to_string(), "downloads".to_string()]
    );

    // Files aren't valid `cd` targets, so they shouldn't be suggested.
    assert!(app.cd_completions("notes").await.is_empty());
}

#[tokio::test]
async fn cd_completions_descends_into_nested_path_segments() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("docs/2024")).unwrap();
    std::fs::create_dir_all(root.path().join("docs/2025")).unwrap();

    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    let mut candidates = app.cd_completions("docs/20").await;
    candidates.sort();
    assert_eq!(
        candidates,
        vec!["docs/2024".to_string(), "docs/2025".to_string()]
    );
}

#[tokio::test]
async fn cd_completions_with_no_vault_selected_and_slash_lists_vault_directories() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("docs")).unwrap();

    let mut vaults = HashMap::new();
    vaults.insert("v1".to_string(), fs_vault("v1", root.path().to_path_buf()));
    let app = make_app(vaults);

    let candidates = app.cd_completions("v1/do").await;
    assert_eq!(candidates, vec!["v1/docs".to_string()]);
}

// --- regressions: moves are native renames; copies never overwrite without --force ---

/// An fs origin with no native `rename`, so moves take the copy-then-delete fallback. Fails
/// `fetch` for any id ending in `fail_on`, to simulate a copy breaking partway.
struct NoRenameOrigin {
    inner: OriginFileSystem,
    fail_on: Option<&'static str>,
}

#[async_trait::async_trait]
impl nimbus_vault::origin::Origin for NoRenameOrigin {
    async fn fetch(&self, id: &ObjectId) -> nimbus_vault::VaultResult<ByteStream> {
        if let Some(suffix) = self.fail_on
            && id.as_str().ends_with(suffix)
        {
            return Err(VaultError::OriginError("simulated failure".to_string()));
        }
        self.inner.fetch(id).await
    }
    async fn list(&self, id: &ObjectId) -> nimbus_vault::VaultResult<Vec<Object>> {
        self.inner.list(id).await
    }
    async fn get(&self, id: &ObjectId) -> nimbus_vault::VaultResult<Object> {
        self.inner.get(id).await
    }
    async fn put(
        &self,
        object: &mut Object,
        destination: &ObjectId,
    ) -> nimbus_vault::VaultResult<Object> {
        self.inner.put(object, destination).await
    }
    async fn send(&self, object: &Object, payload: ByteStream) -> nimbus_vault::VaultResult<()> {
        self.inner.send(object, payload).await
    }
    async fn delete(&self, id: &ObjectId) -> nimbus_vault::VaultResult<()> {
        self.inner.delete(id).await
    }
}

fn no_rename_vault(name: &str, root: PathBuf, fail_on: Option<&'static str>) -> Vault {
    let origin = NoRenameOrigin {
        inner: OriginFileSystem::new(root),
        fail_on,
    };
    Vault::from_parts(name.to_string(), Arc::new(origin), ObjectId::from("")).unwrap()
}

fn single_vault_app(vault: Vault) -> App {
    let name = vault.get_name().clone();
    let mut vaults = HashMap::new();
    vaults.insert(name.clone(), vault);
    let mut app = make_app(vaults);
    app.select(name).unwrap();
    app
}

#[cfg(unix)]
fn inode(path: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).unwrap().ino()
}

#[cfg(unix)]
#[tokio::test]
async fn mv_within_a_vault_is_a_native_rename() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("big/nested")).unwrap();
    std::fs::write(root.path().join("big/nested/a.txt"), b"data").unwrap();
    std::fs::create_dir(root.path().join("archive")).unwrap();
    let before = inode(&root.path().join("big"));
    let mut app = single_vault_app(fs_vault("v1", root.path().to_path_buf()));

    app.mv("big".to_string(), "archive".to_string(), None)
        .await
        .unwrap();

    // Same inode: the directory was renamed, not copied and deleted.
    assert_eq!(inode(&root.path().join("archive/big")), before);
    assert!(!root.path().join("big").exists());
    assert_eq!(
        std::fs::read(root.path().join("archive/big/nested/a.txt")).unwrap(),
        b"data"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn rename_is_a_native_rename() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("docs")).unwrap();
    std::fs::write(root.path().join("docs/a.txt"), b"x").unwrap();
    let before = inode(&root.path().join("docs"));
    let mut app = single_vault_app(fs_vault("v1", root.path().to_path_buf()));

    app.rename("docs".to_string(), "papers".to_string(), None)
        .await
        .unwrap();
    assert_eq!(inode(&root.path().join("papers")), before);
    assert!(root.path().join("papers/a.txt").exists());
}

#[tokio::test]
async fn mv_falls_back_to_copy_and_delete_without_a_native_rename() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("docs/deep")).unwrap();
    std::fs::write(root.path().join("docs/deep/a.txt"), b"data").unwrap();
    std::fs::create_dir(root.path().join("archive")).unwrap();
    let mut app = single_vault_app(no_rename_vault("v1", root.path().to_path_buf(), None));

    app.mv("docs".to_string(), "archive".to_string(), None)
        .await
        .unwrap();
    assert!(!root.path().join("docs").exists());
    assert_eq!(
        std::fs::read(root.path().join("archive/docs/deep/a.txt")).unwrap(),
        b"data"
    );
}

#[tokio::test]
async fn a_failed_fallback_move_leaves_the_source_and_no_partial_copy() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("docs")).unwrap();
    std::fs::write(root.path().join("docs/1.txt"), b"one").unwrap();
    std::fs::write(root.path().join("docs/2.txt"), b"two").unwrap();
    std::fs::create_dir(root.path().join("archive")).unwrap();
    let mut app = single_vault_app(no_rename_vault(
        "v1",
        root.path().to_path_buf(),
        Some("2.txt"),
    ));

    let result = app
        .mv("docs".to_string(), "archive".to_string(), None)
        .await;
    assert!(result.is_err());
    // The source is intact and the half-made copy was removed.
    assert_eq!(
        std::fs::read(root.path().join("docs/1.txt")).unwrap(),
        b"one"
    );
    assert_eq!(
        std::fs::read(root.path().join("docs/2.txt")).unwrap(),
        b"two"
    );
    assert!(!root.path().join("archive/docs").exists());
}

#[tokio::test]
async fn cp_into_a_directory_holding_the_same_name_needs_force() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"), b"new").unwrap();
    std::fs::create_dir(root.path().join("dir")).unwrap();
    std::fs::write(root.path().join("dir/a.txt"), b"old").unwrap();
    let mut app = single_vault_app(fs_vault("v1", root.path().to_path_buf()));

    let refused = app
        .cp("a.txt".to_string(), "dir".to_string(), None)
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("--force"), "{refused}");
    assert_eq!(
        std::fs::read(root.path().join("dir/a.txt")).unwrap(),
        b"old"
    );

    app.cp_with("a.txt".to_string(), "dir".to_string(), None, true)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(root.path().join("dir/a.txt")).unwrap(),
        b"new"
    );
}

#[tokio::test]
async fn cp_onto_an_existing_file_path_overwrites_only_with_force() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"), b"new").unwrap();
    std::fs::write(root.path().join("b.txt"), b"old").unwrap();
    let mut app = single_vault_app(fs_vault("v1", root.path().to_path_buf()));

    assert!(
        app.cp("a.txt".to_string(), "b.txt".to_string(), None)
            .await
            .is_err()
    );
    app.cp_with("a.txt".to_string(), "b.txt".to_string(), None, true)
        .await
        .unwrap();
    assert_eq!(std::fs::read(root.path().join("b.txt")).unwrap(), b"new");
}

#[tokio::test]
async fn mv_with_force_replaces_an_existing_file() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"), b"new").unwrap();
    std::fs::create_dir(root.path().join("dir")).unwrap();
    std::fs::write(root.path().join("dir/a.txt"), b"old").unwrap();
    let mut app = single_vault_app(fs_vault("v1", root.path().to_path_buf()));

    assert!(
        app.mv("a.txt".to_string(), "dir".to_string(), None)
            .await
            .is_err()
    );
    assert!(root.path().join("a.txt").exists());
    app.mv_with("a.txt".to_string(), "dir".to_string(), None, true)
        .await
        .unwrap();
    assert!(!root.path().join("a.txt").exists());
    assert_eq!(
        std::fs::read(root.path().join("dir/a.txt")).unwrap(),
        b"new"
    );
}

#[tokio::test]
async fn a_file_never_replaces_a_directory_even_with_force() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("thing"), b"a file").unwrap();
    std::fs::create_dir_all(root.path().join("dir/thing")).unwrap();
    std::fs::write(root.path().join("dir/thing/keep.txt"), b"keep").unwrap();
    let mut app = single_vault_app(fs_vault("v1", root.path().to_path_buf()));

    for force in [false, true] {
        let err = app
            .cp_with("thing".to_string(), "dir".to_string(), None, force)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("is a directory"), "{err}");
    }
    assert_eq!(
        std::fs::read(root.path().join("dir/thing/keep.txt")).unwrap(),
        b"keep"
    );
}

#[tokio::test]
async fn put_and_get_refuse_to_overwrite_without_force() {
    let local_root = tempfile::tempdir().unwrap();
    let remote_root = tempfile::tempdir().unwrap();
    std::fs::write(local_root.path().join("a.txt"), b"local").unwrap();
    std::fs::write(remote_root.path().join("a.txt"), b"remote").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert(
        LOCAL_VAULT_NAME.to_string(),
        fs_vault(LOCAL_VAULT_NAME, local_root.path().to_path_buf()),
    );
    vaults.insert(
        "v1".to_string(),
        fs_vault("v1", remote_root.path().to_path_buf()),
    );
    let mut app = make_app(vaults);
    app.select("v1".to_string()).unwrap();

    let local_file = local_root
        .path()
        .join("a.txt")
        .to_string_lossy()
        .into_owned();
    assert!(app.put(local_file.clone(), None, None).await.is_err());
    assert!(app.get("a.txt".to_string(), None, None).await.is_err());
    assert_eq!(
        std::fs::read(remote_root.path().join("a.txt")).unwrap(),
        b"remote"
    );
    assert_eq!(
        std::fs::read(local_root.path().join("a.txt")).unwrap(),
        b"local"
    );

    app.put_with(local_file, None, None, true).await.unwrap();
    assert_eq!(
        std::fs::read(remote_root.path().join("a.txt")).unwrap(),
        b"local"
    );
}

#[tokio::test]
async fn write_object_bytes_stamps_a_new_modification_time() {
    // An edit saved back must look newer than before; reusing the old time (as a copy does)
    // would make push/pull treat the edited file as unchanged or older.
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("a.txt");
    std::fs::write(&path, b"old").unwrap();
    let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(old_time)
        .unwrap();
    let app = single_vault_app(fs_vault("v1", root.path().to_path_buf()));

    app.write_object_bytes(ObjectId::from("a.txt"), b"edited".to_vec())
        .await
        .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"edited");
    assert!(std::fs::metadata(&path).unwrap().modified().unwrap() > old_time);
}

// --- regressions: the session file is written atomically and merged, not clobbered ---

fn registry_on_disk(path: &Path) -> HashMap<String, PathBuf> {
    let saved: SavedState = toml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    saved.vault_configs
}

#[test]
fn two_sessions_registering_vaults_keep_both() {
    // The CLI and TUI open at the same time: each used to overwrite the whole registry, so the
    // vault registered in one vanished when the other saved.
    let dir = tempfile::tempdir().unwrap();
    let shared = dir.path().join("session.toml");
    let a_cfg = write_vault_config(dir.path(), "a.toml", "vault-a");
    let b_cfg = write_vault_config(dir.path(), "b.toml", "vault-b");
    let mut first = make_app(HashMap::new());
    let mut second = make_app(HashMap::new());
    first.state_path = shared.clone();
    second.state_path = shared.clone();

    first.new_vault(a_cfg.clone()).unwrap();
    second.new_vault(b_cfg.clone()).unwrap();
    // Any later save from the first session (e.g. on exit) must not drop vault-b either.
    first.save().unwrap();

    let registry = registry_on_disk(&shared);
    assert_eq!(
        registry.get("vault-a"),
        Some(&a_cfg.canonicalize().unwrap())
    );
    assert_eq!(
        registry.get("vault-b"),
        Some(&b_cfg.canonicalize().unwrap())
    );
}

#[test]
fn a_vault_forgotten_in_one_session_is_not_brought_back_by_another() {
    let dir = tempfile::tempdir().unwrap();
    let shared = dir.path().join("session.toml");
    let cfg = write_vault_config(dir.path(), "a.toml", "vault-a");
    let mut first = make_app(HashMap::new());
    first.state_path = shared.clone();
    first.new_vault(cfg.clone()).unwrap();

    // A second session that started while vault-a was registered...
    let mut second = make_app(HashMap::new());
    second.state_path = shared.clone();
    second.vault_configs.insert("vault-a".to_string(), cfg);
    // ...doesn't resurrect it after the first session forgets it.
    first.forget_vault("vault-a".to_string()).unwrap();
    second.save().unwrap();

    assert!(!registry_on_disk(&shared).contains_key("vault-a"));
}

#[test]
fn a_corrupt_session_file_is_moved_aside_instead_of_blocking_startup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.toml");
    std::fs::write(&path, "vault_configs = { truncated").unwrap();

    let mut warnings = Vec::new();
    let saved = App::load_state(&path, &mut warnings).unwrap();
    assert!(saved.vault_configs.is_empty());
    assert!(!path.exists());
    assert!(warnings[0].contains("session.toml.bak"), "{warnings:?}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("session.toml.bak")).unwrap(),
        "vault_configs = { truncated"
    );
}

#[test]
fn a_missing_session_file_is_a_fresh_session() {
    let dir = tempfile::tempdir().unwrap();
    let saved = App::load_state(&dir.path().join("none.toml"), &mut Vec::new()).unwrap();
    assert!(saved.vault_configs.is_empty() && saved.current_vault.is_none());
}

#[cfg(unix)]
#[test]
fn the_session_file_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let mut app = make_app(HashMap::new());
    app.state_path = dir.path().join("session.toml");
    app.save().unwrap();
    let mode = std::fs::metadata(&app.state_path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);
}

// --- regressions: saving an edit back never overwrites a change made meanwhile ---

#[tokio::test]
async fn save_edit_writes_when_nothing_changed_since_opening() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"), b"v1").unwrap();
    let app = single_vault_app(fs_vault("v1", root.path().to_path_buf()));

    let opened = app.fresh_object(ObjectId::from("a.txt")).await.unwrap();
    let outcome = app.save_edit(&opened, b"edited".to_vec()).await.unwrap();
    let SaveOutcome::Saved { baseline } = outcome else {
        panic!("the edit should have been saved");
    };
    assert_eq!(baseline.get_meta().unwrap().size, Some(6));
    assert_eq!(std::fs::read(root.path().join("a.txt")).unwrap(), b"edited");
}

#[tokio::test]
async fn save_edit_refuses_when_the_object_changed_while_editing() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("a.txt");
    std::fs::write(&path, b"v1").unwrap();
    let app = single_vault_app(fs_vault("v1", root.path().to_path_buf()));

    let opened = app.fresh_object(ObjectId::from("a.txt")).await.unwrap();
    // Someone else saves a new version while the editor is open.
    std::fs::write(&path, b"saved elsewhere in the meantime").unwrap();

    let outcome = app.save_edit(&opened, b"my edit".to_vec()).await.unwrap();
    assert!(matches!(outcome, SaveOutcome::ChangedMeanwhile));
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"saved elsewhere in the meantime"
    );
}

#[tokio::test]
async fn save_edit_through_a_nested_origin_vault_refuses_an_external_edit_after_listing() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("a.txt");
    std::fs::write(&path, b"v1").unwrap();
    let app = single_vault_app(fs_vault_through_origin_vault(
        "v1",
        root.path().to_path_buf(),
    ));

    // Listing fills the wrapped vault's cache for `a.txt`; the baseline is the object as
    // listed, which is what a frontend hands to the editor.
    let opened = app
        .list_cwd()
        .await
        .unwrap()
        .into_iter()
        .find(|object| object.get_name() == "a.txt")
        .unwrap();
    assert_eq!(opened.get_meta().unwrap().size, Some(2));

    // Someone else rewrites the backing file with a different size while the editor is open.
    std::fs::write(&path, b"external edit, longer").unwrap();

    let outcome = app
        .save_edit_in("v1", &opened, b"my edit".to_vec())
        .await
        .unwrap();
    assert!(
        matches!(outcome, SaveOutcome::ChangedMeanwhile),
        "{outcome:?}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"external edit, longer");
}

#[tokio::test]
async fn save_edit_through_a_nested_origin_vault_saves_when_the_file_is_unchanged() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("a.txt");
    std::fs::write(&path, b"v1").unwrap();
    let app = single_vault_app(fs_vault_through_origin_vault(
        "v1",
        root.path().to_path_buf(),
    ));

    let opened = app
        .list_cwd()
        .await
        .unwrap()
        .into_iter()
        .find(|object| object.get_name() == "a.txt")
        .unwrap();

    let outcome = app
        .save_edit_in("v1", &opened, b"edited".to_vec())
        .await
        .unwrap();
    let SaveOutcome::Saved { baseline } = outcome else {
        panic!("the edit should have been saved: {outcome:?}");
    };
    assert_eq!(baseline.get_meta().unwrap().size, Some(6));
    assert_eq!(std::fs::read(&path).unwrap(), b"edited");
}

// --- regression: saving an edit keeps the object's metadata, only resetting `modified` ---

#[cfg(unix)]
#[tokio::test]
async fn write_object_bytes_keeps_per_object_metadata_for_send_cmd() {
    // It used to replace the metadata with `Metadata::new()` plus the size, so a `send_cmd`
    // using the object's own `{bucket}` extra (or `{content_type}`) ran with the literal braces.
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().display();
    let object_json = r#"{"Leaf":{"name":"a.txt","id":"a.txt","meta":{"size":3,"content_type":"text/plain","modified":"2026-01-01T00:00:00Z","extra":{"bucket":"b1"}}}}"#;
    let origin = nimbus_vault::origin::command::OriginCommand::new(
        "true".to_string(),
        "echo []".to_string(),
        format!("echo '{object_json}'"),
        "true".to_string(),
        format!(
            "cat > {d}/out-{{bucket}}; printf %s {{content_type}} > {d}/ct; \
             printf %s {{size}} > {d}/size; printf %s {{modified}} > {d}/modified"
        ),
        "true".to_string(),
        None,
    );
    let vault = Vault::from_parts("c".to_string(), Arc::new(origin), ObjectId::from("")).unwrap();
    let app = single_vault_app(vault);

    app.write_object_bytes(ObjectId::from("a.txt"), b"edited".to_vec())
        .await
        .unwrap();

    assert_eq!(std::fs::read(dir.path().join("out-b1")).unwrap(), b"edited");
    assert!(!dir.path().join("out-{bucket}").exists());
    assert_eq!(
        std::fs::read_to_string(dir.path().join("ct")).unwrap(),
        "text/plain"
    );
    // The size follows the new content; the old modification time is not reused.
    assert_eq!(
        std::fs::read_to_string(dir.path().join("size")).unwrap(),
        "6"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("modified")).unwrap(),
        ""
    );
}

// --- regression: `mv --force` onto an existing directory behaves the same on every origin ---

/// `docs/` (with `a.txt`) and `dest/docs/` (with `b.txt`) in one vault root.
fn two_docs_dirs() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("docs")).unwrap();
    std::fs::write(root.path().join("docs/a.txt"), b"a").unwrap();
    std::fs::create_dir_all(root.path().join("dest/docs")).unwrap();
    std::fs::write(root.path().join("dest/docs/b.txt"), b"b").unwrap();
    root
}

#[tokio::test]
async fn mv_force_refuses_to_replace_a_directory_with_or_without_a_native_rename() {
    // Before: the fs origin's native rename failed with an origin error, while an origin
    // without one merged the two trees and deleted the source.
    for native in [true, false] {
        let root = two_docs_dirs();
        let vault = match native {
            true => fs_vault("v1", root.path().to_path_buf()),
            false => no_rename_vault("v1", root.path().to_path_buf(), None),
        };
        let mut app = single_vault_app(vault);

        let err = app
            .mv_with("docs".to_string(), "dest".to_string(), None, true)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("can't replace a directory"),
            "{err}"
        );
        // Nothing moved or merged.
        assert!(root.path().join("docs/a.txt").exists(), "native={native}");
        assert!(
            !root.path().join("dest/docs/a.txt").exists(),
            "native={native}"
        );
        assert!(
            root.path().join("dest/docs/b.txt").exists(),
            "native={native}"
        );
    }
}

#[tokio::test]
async fn cp_force_merges_into_an_existing_directory_on_every_origin() {
    for native in [true, false] {
        let root = two_docs_dirs();
        let vault = match native {
            true => fs_vault("v1", root.path().to_path_buf()),
            false => no_rename_vault("v1", root.path().to_path_buf(), None),
        };
        let mut app = single_vault_app(vault);

        app.cp_with("docs".to_string(), "dest".to_string(), None, true)
            .await
            .unwrap();
        assert!(
            root.path().join("dest/docs/a.txt").exists(),
            "native={native}"
        );
        assert!(
            root.path().join("dest/docs/b.txt").exists(),
            "native={native}"
        );
        assert!(root.path().join("docs/a.txt").exists(), "native={native}");
    }
}

#[tokio::test]
async fn mv_force_still_replaces_a_file() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"), b"new").unwrap();
    std::fs::create_dir(root.path().join("dest")).unwrap();
    std::fs::write(root.path().join("dest/a.txt"), b"old").unwrap();
    for native in [true, false] {
        std::fs::write(root.path().join("a.txt"), b"new").unwrap();
        std::fs::write(root.path().join("dest/a.txt"), b"old").unwrap();
        let vault = match native {
            true => fs_vault("v1", root.path().to_path_buf()),
            false => no_rename_vault("v1", root.path().to_path_buf(), None),
        };
        let mut app = single_vault_app(vault);
        app.mv_with("a.txt".to_string(), "dest".to_string(), None, true)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read(root.path().join("dest/a.txt")).unwrap(),
            b"new"
        );
        assert!(!root.path().join("a.txt").exists(), "native={native}");
    }
}

// --- session file location ---

#[test]
fn session_path_prefers_the_state_dir() {
    let path = App::session_path(Some("/state".into()), Some("/data".into())).unwrap();
    assert_eq!(path, PathBuf::from("/state/nimbus/session.toml"));
}

#[test]
fn session_path_falls_back_to_the_local_data_dir() {
    let path = App::session_path(None, Some("/data".into())).unwrap();
    assert_eq!(path, PathBuf::from("/data/nimbus/session.toml"));
}

#[test]
fn session_file_is_the_session_path_for_this_system() {
    let expected = App::session_path(dirs::state_dir(), dirs::data_local_dir()).ok();
    assert_eq!(App::session_file().ok(), expected);
    if let Some(path) = expected {
        assert!(path.ends_with("nimbus/session.toml"), "{}", path.display());
    }
}

#[test]
fn session_path_refuses_to_guess_without_either_dir() {
    assert!(App::session_path(None, None).is_err());
}

#[test]
fn legacy_session_path_is_under_the_temp_dir_without_a_state_dir() {
    assert_eq!(
        App::legacy_session_path(None, Path::new("/tmp")),
        Some(PathBuf::from("/tmp/nimbus/session.toml"))
    );
}

#[test]
fn a_legacy_session_file_is_ignored_when_there_is_a_state_dir() {
    // No older version wrote to the temp dir on such a system, so a file there is someone
    // else's: it must not even be looked at.
    assert_eq!(
        App::legacy_session_path(Some(Path::new("/state")), Path::new("/tmp")),
        None
    );
}

/// A legacy and a new session path in one scratch dir; the new one's parent doesn't exist yet.
fn session_paths(dir: &Path) -> (PathBuf, PathBuf) {
    let legacy = dir.join("tmp/nimbus/session.toml");
    std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    (dir.join("state/nimbus/session.toml"), legacy)
}

#[test]
fn migrating_moves_a_legacy_session_file_and_makes_it_private() {
    let dir = tempfile::tempdir().unwrap();
    let (new, legacy) = session_paths(dir.path());
    std::fs::write(&legacy, "current_vault = \"old\"\n").unwrap();

    let outcome = App::migrate_legacy_session(&new, &legacy).unwrap();

    assert_eq!(outcome, LegacySession::Moved);
    assert!(!legacy.exists());
    assert_eq!(
        std::fs::read_to_string(&new).unwrap(),
        "current_vault = \"old\"\n"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&new).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[test]
fn migrating_keeps_the_new_session_file_when_both_exist() {
    let dir = tempfile::tempdir().unwrap();
    let (new, legacy) = session_paths(dir.path());
    std::fs::create_dir_all(new.parent().unwrap()).unwrap();
    std::fs::write(&legacy, "current_vault = \"old\"\n").unwrap();
    std::fs::write(&new, "current_vault = \"new\"\n").unwrap();

    let outcome = App::migrate_legacy_session(&new, &legacy).unwrap();

    assert_eq!(outcome, LegacySession::KeptNew);
    assert_eq!(
        std::fs::read_to_string(&new).unwrap(),
        "current_vault = \"new\"\n"
    );
    assert_eq!(
        std::fs::read_to_string(&legacy).unwrap(),
        "current_vault = \"old\"\n"
    );
}

#[test]
fn migrating_does_nothing_without_a_legacy_session_file() {
    let dir = tempfile::tempdir().unwrap();
    let (new, legacy) = session_paths(dir.path());

    let outcome = App::migrate_legacy_session(&new, &legacy).unwrap();

    assert_eq!(outcome, LegacySession::None);
    assert!(!new.exists());
}

/// Asserts that migrating refuses the legacy file, leaving it (and the new path) untouched.
#[cfg(unix)]
fn assert_migration_refused(new: &Path, legacy: &Path, why: &str) {
    let before = std::fs::symlink_metadata(legacy).unwrap();
    match App::migrate_legacy_session(new, legacy).unwrap() {
        LegacySession::Refused(reason) => assert!(reason.contains(why), "{reason}"),
        other => panic!("expected a refusal ({why}), got {other:?}"),
    }
    assert!(!new.exists());
    let after = std::fs::symlink_metadata(legacy).unwrap();
    assert_eq!(before.file_type(), after.file_type());
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(unix)]
#[test]
fn a_group_or_world_writable_legacy_session_file_is_refused() {
    for mode in [0o620, 0o602, 0o666] {
        let dir = tempfile::tempdir().unwrap();
        let (new, legacy) = session_paths(dir.path());
        std::fs::write(&legacy, "current_vault = \"planted\"\n").unwrap();
        set_mode(&legacy, mode);
        assert_migration_refused(&new, &legacy, "writable by other users");
    }
}

#[cfg(unix)]
#[test]
fn a_symlinked_legacy_session_file_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (new, legacy) = session_paths(dir.path());
    let target = dir.path().join("elsewhere.toml");
    std::fs::write(&target, "current_vault = \"planted\"\n").unwrap();
    std::os::unix::fs::symlink(&target, &legacy).unwrap();
    assert_migration_refused(&new, &legacy, "not a regular file");
}

#[cfg(unix)]
#[test]
fn a_legacy_session_file_in_a_writable_directory_is_refused() {
    for mode in [0o775, 0o777, 0o1777] {
        let dir = tempfile::tempdir().unwrap();
        let (new, legacy) = session_paths(dir.path());
        std::fs::write(&legacy, "current_vault = \"planted\"\n").unwrap();
        set_mode(legacy.parent().unwrap(), mode);
        assert_migration_refused(&new, &legacy, "writable by other users");
    }
}

#[cfg(unix)]
#[test]
fn a_symlinked_legacy_session_directory_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    std::fs::create_dir(&real).unwrap();
    std::fs::write(real.join("session.toml"), "current_vault = \"planted\"\n").unwrap();
    std::fs::create_dir(dir.path().join("tmp")).unwrap();
    std::os::unix::fs::symlink(&real, dir.path().join("tmp/nimbus")).unwrap();
    let new = dir.path().join("state/nimbus/session.toml");
    let legacy = dir.path().join("tmp/nimbus/session.toml");
    assert_migration_refused(&new, &legacy, "not a directory");
}

// A file owned by another uid can't be created without root, so ownership is checked through
// `check_owned_entry` directly, with an owner that isn't the file's.
#[cfg(unix)]
#[test]
fn a_legacy_session_file_owned_by_another_user_is_refused() {
    use std::os::unix::fs::MetadataExt;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("session.toml");
    std::fs::write(&file, "").unwrap();
    let mine = std::fs::metadata(&file).unwrap().uid();

    assert!(App::check_owned_entry(&file, false, mine).is_ok());
    let error = App::check_owned_entry(&file, false, mine.wrapping_add(1)).unwrap_err();
    assert!(error.contains("owned by uid"), "{error}");
    let error = App::check_owned_entry(dir.path(), true, mine.wrapping_add(1)).unwrap_err();
    assert!(error.contains("owned by uid"), "{error}");
}

// --- warnings are collected for the frontend ---

/// A crypt vault config in `dir` over a local `data` dir, with its key file at `mode`.
#[cfg(unix)]
fn crypt_vault_config(dir: &Path, mode: u32) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir.join("data")).unwrap();
    nimbus_vault::crypt::create_key_file(&dir.join("v.key")).unwrap();
    std::fs::set_permissions(dir.join("v.key"), std::fs::Permissions::from_mode(mode)).unwrap();
    let path = dir.join("v.toml");
    std::fs::write(
        &path,
        "name = \"secure\"\n\n[origin_config]\ntype = \"crypt\"\nkey_file = \"v.key\"\n\n\
         [origin_config.inner]\ntype = \"fs\"\nroot = \"data\"\n",
    )
    .unwrap();
    path
}

#[cfg(unix)]
#[test]
fn registering_a_vault_with_an_exposed_key_file_leaves_a_warning_to_take() {
    let dir = tempfile::tempdir().unwrap();
    let config = crypt_vault_config(dir.path(), 0o644);
    let mut app = make_app(HashMap::new());

    app.new_vault(config).unwrap();

    let warnings = app.take_warnings();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains("accessible to other users"),
        "{warnings:?}"
    );
    assert!(app.take_warnings().is_empty(), "taking drains them");
}

#[cfg(unix)]
#[test]
fn an_encrypted_vault_alone_is_nothing_to_warn_a_client_about() {
    let dir = tempfile::tempdir().unwrap();
    let config = crypt_vault_config(dir.path(), 0o600);
    let mut app = make_app(HashMap::new());
    app.new_vault(config).unwrap();
    assert!(app.take_warnings().is_empty());
}

// --- upload / download of paths a frontend's file picker chose ---

/// An app with one fs vault `v1` over a fresh tempdir (returned too) and no `LOCAL`, so nothing
/// below can lean on a local root.
fn upload_app() -> (App, tempfile::TempDir) {
    let root = tempfile::tempdir().unwrap();
    let app = single_vault_app(fs_vault("v1", root.path().to_path_buf()));
    assert!(!app.handle().has_vault(LOCAL_VAULT_NAME));
    (app, root)
}

/// `docs/a.txt` (5 bytes) and `docs/sub/b.txt` (11 bytes) under `dir`; returns `dir/docs`.
fn nested_docs(dir: &Path) -> PathBuf {
    let docs = dir.join("docs");
    std::fs::create_dir_all(docs.join("sub")).unwrap();
    std::fs::write(docs.join("a.txt"), b"alpha").unwrap();
    std::fs::write(docs.join("sub").join("b.txt"), b"bravo-bravo").unwrap();
    docs
}

/// A `Progress` that records every event, and the record.
fn recording_progress() -> (Progress, Arc<std::sync::Mutex<Vec<TransferEvent>>>) {
    let events = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = events.clone();
    let progress = Progress::new(move |event| sink.lock().unwrap().push(event));
    (progress, events)
}

/// Each reported file with its announced size and the bytes reported after it, in order.
fn per_file(events: &[TransferEvent]) -> Vec<(PathBuf, Option<u64>, u64)> {
    let mut files: Vec<(PathBuf, Option<u64>, u64)> = Vec::new();
    for event in events {
        match event {
            TransferEvent::File { path, size } => files.push((path.clone(), *size, 0)),
            TransferEvent::Bytes(n) => files.last_mut().expect("bytes before any file").2 += n,
            TransferEvent::Total { .. } => {}
        }
    }
    files.sort();
    files
}

#[tokio::test]
async fn upload_copies_a_file_from_outside_any_local_root() {
    let (app, root) = upload_app();
    let elsewhere = tempfile::tempdir().unwrap();
    let file = elsewhere.path().join("report.pdf");
    std::fs::write(&file, b"%PDF").unwrap();

    app.upload(&file, "v1", Path::new("/"), None, false, None)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(root.path().join("report.pdf")).unwrap(),
        b"%PDF"
    );
    assert!(file.exists(), "an upload copies; the original stays");
}

#[tokio::test]
async fn upload_copies_a_nested_directory_into_a_subdirectory() {
    let (app, root) = upload_app();
    std::fs::create_dir(root.path().join("inbox")).unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let docs = nested_docs(elsewhere.path());

    app.upload(&docs, "v1", Path::new("/inbox"), None, false, None)
        .await
        .unwrap();
    let copied = root.path().join("inbox").join("docs");
    assert_eq!(std::fs::read(copied.join("a.txt")).unwrap(), b"alpha");
    assert_eq!(
        std::fs::read(copied.join("sub").join("b.txt")).unwrap(),
        b"bravo-bravo"
    );
}

#[tokio::test]
async fn upload_with_a_name_lands_under_that_name() {
    let (app, root) = upload_app();
    let elsewhere = tempfile::tempdir().unwrap();
    let docs = nested_docs(elsewhere.path());
    let file = elsewhere.path().join("a.txt");
    std::fs::write(&file, b"x").unwrap();

    app.upload(
        &file,
        "v1",
        Path::new("/"),
        Some("renamed.txt"),
        false,
        None,
    )
    .await
    .unwrap();
    app.upload(&docs, "v1", Path::new("/"), Some("papers"), false, None)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(root.path().join("renamed.txt")).unwrap(),
        b"x"
    );
    assert!(
        root.path()
            .join("papers")
            .join("sub")
            .join("b.txt")
            .exists()
    );
    assert!(!root.path().join("a.txt").exists());
    assert!(!root.path().join("docs").exists());
}

#[tokio::test]
async fn upload_rejects_a_name_that_is_not_one_path_component() {
    let (app, _root) = upload_app();
    let elsewhere = tempfile::tempdir().unwrap();
    let file = elsewhere.path().join("a.txt");
    std::fs::write(&file, b"x").unwrap();

    for name in ["../escape.txt", "a/b.txt", "", ".."] {
        let result = app
            .upload(&file, "v1", Path::new("/"), Some(name), false, None)
            .await;
        assert!(result.is_err(), "{name:?} should be refused");
    }
}

#[tokio::test]
async fn upload_refuses_an_existing_name_unless_forced() {
    let (app, root) = upload_app();
    std::fs::write(root.path().join("a.txt"), b"old").unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let file = elsewhere.path().join("a.txt");
    std::fs::write(&file, b"new").unwrap();

    let err = app
        .upload(&file, "v1", Path::new("/"), None, false, None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("already exists"), "{err}");
    assert_eq!(std::fs::read(root.path().join("a.txt")).unwrap(), b"old");

    app.upload(&file, "v1", Path::new("/"), None, true, None)
        .await
        .unwrap();
    assert_eq!(std::fs::read(root.path().join("a.txt")).unwrap(), b"new");
}

#[tokio::test]
async fn upload_never_swaps_a_file_and_a_directory_even_forced() {
    let (app, root) = upload_app();
    std::fs::create_dir(root.path().join("a.txt")).unwrap();
    std::fs::write(root.path().join("docs"), b"a file").unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let file = elsewhere.path().join("a.txt");
    std::fs::write(&file, b"new").unwrap();
    let docs = nested_docs(elsewhere.path());

    let err = app
        .upload(&file, "v1", Path::new("/"), None, true, None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("is a directory"), "{err}");
    let err = app
        .upload(&docs, "v1", Path::new("/"), None, true, None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("is a file"), "{err}");
    assert!(root.path().join("a.txt").is_dir());
    assert_eq!(std::fs::read(root.path().join("docs")).unwrap(), b"a file");
}

#[tokio::test]
async fn upload_of_a_missing_path_names_it() {
    let (app, _root) = upload_app();
    let elsewhere = tempfile::tempdir().unwrap();
    let missing = elsewhere.path().join("gone.txt");

    let err = app
        .upload(&missing, "v1", Path::new("/"), None, false, None)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains(&missing.display().to_string()),
        "{err}"
    );
}

#[tokio::test]
async fn upload_into_a_missing_vault_directory_or_vault_errors() {
    let (app, _root) = upload_app();
    let elsewhere = tempfile::tempdir().unwrap();
    let file = elsewhere.path().join("a.txt");
    std::fs::write(&file, b"x").unwrap();

    let err = app
        .upload(&file, "v1", Path::new("/nowhere"), None, false, None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("/nowhere"), "{err}");
    assert!(
        app.upload(&file, "missing", Path::new("/"), None, false, None)
            .await
            .is_err()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn upload_of_a_symlink_copies_its_target_under_the_links_name() {
    let (app, root) = upload_app();
    let target_dir = tempfile::tempdir().unwrap();
    let link_dir = tempfile::tempdir().unwrap();
    let target = target_dir.path().join("real.txt");
    std::fs::write(&target, b"contents").unwrap();
    let link = link_dir.path().join("link.txt");
    std::os::unix::fs::symlink(&target, &link).unwrap();

    app.upload(&link, "v1", Path::new("/"), None, false, None)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(root.path().join("link.txt")).unwrap(),
        b"contents"
    );
}

/// `home/project` holding `a.txt`, beside `home/secret.txt` and `home/.ssh/id_rsa`: the
/// layout where a link inside the project could reach its neighbours. Returns `home/project`.
#[cfg(unix)]
fn project_beside_secrets(home: &Path) -> PathBuf {
    let project = home.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(home.join(".ssh")).unwrap();
    std::fs::write(project.join("a.txt"), b"alpha").unwrap();
    std::fs::write(home.join("secret.txt"), b"TOPSECRET").unwrap();
    std::fs::write(home.join(".ssh").join("id_rsa"), b"PRIVATEKEY").unwrap();
    project
}

#[cfg(unix)]
#[tokio::test]
async fn upload_never_follows_a_link_out_of_the_folder_to_its_siblings() {
    for (link, target) in [("notes", "../secret.txt"), ("keys", "../.ssh")] {
        let (app, root) = upload_app();
        let home = tempfile::tempdir().unwrap();
        let project = project_beside_secrets(home.path());
        std::os::unix::fs::symlink(target, project.join(link)).unwrap();

        let result = app
            .upload(&project, "v1", Path::new("/"), None, false, None)
            .await;
        assert!(result.is_err(), "{link} -> {target} was followed");
        assert!(
            !root.path().join("project").exists(),
            "the failed upload removes what it wrote"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn upload_of_a_folder_with_a_link_to_its_parent_fails_without_walking_it() {
    let (app, root) = upload_app();
    let home = tempfile::tempdir().unwrap();
    let project = project_beside_secrets(home.path());
    std::os::unix::fs::symlink("..", project.join("up")).unwrap();

    let error = app
        .upload(&project, "v1", Path::new("/"), None, false, None)
        .await
        .unwrap_err();
    // Refused at the link itself, not after re-listing the parent at every level.
    assert!(
        format!("{error:#}").contains("\"up\": it escapes"),
        "{error:#}"
    );
    assert!(!root.path().join("project").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn upload_of_a_folder_with_a_symlink_loop_finishes_with_an_error() {
    let (app, root) = upload_app();
    for mutual in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("a.txt"), b"alpha").unwrap();
        if mutual {
            std::fs::create_dir_all(project.join("a")).unwrap();
            std::fs::create_dir_all(project.join("b")).unwrap();
            std::os::unix::fs::symlink("../b", project.join("a/to-b")).unwrap();
            std::os::unix::fs::symlink("../a", project.join("b/to-a")).unwrap();
        } else {
            std::os::unix::fs::symlink(".", project.join("loop")).unwrap();
        }
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            app.upload(&project, "v1", Path::new("/"), None, false, None),
        )
        .await
        .expect("an upload with a symlink loop must not recurse forever");
        assert!(outcome.is_err(), "mutual={mutual}");
        assert!(
            !root.path().join("project").exists(),
            "the failed upload removes what it wrote (mutual={mutual})"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn snapshot_transfers_with_symlink_loops_in_a_vault_fail_without_crashing() {
    for mutual in [false, true] {
        let vault_root = tempfile::tempdir().unwrap();
        let docs = vault_root.path().join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        std::fs::write(docs.join("a.txt"), b"alpha").unwrap();
        if mutual {
            std::fs::create_dir_all(docs.join("a")).unwrap();
            std::fs::create_dir_all(docs.join("b")).unwrap();
            std::os::unix::fs::symlink("../b", docs.join("a/to-b")).unwrap();
            std::os::unix::fs::symlink("../a", docs.join("b/to-a")).unwrap();
        } else {
            std::os::unix::fs::symlink(".", docs.join("loop")).unwrap();
        }
        let mut app = single_vault_app(fs_vault("v1", vault_root.path().to_path_buf()));

        let copy = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            app.cp("docs".into(), "copy".into(), None),
        )
        .await
        .expect("a copy with a symlink loop must finish");
        assert!(copy.is_err(), "mutual={mutual}");
        assert!(!vault_root.path().join("copy").exists());

        let target = tempfile::tempdir().unwrap();
        let download = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            app.download("v1", Path::new("/docs"), target.path(), None, false, None),
        )
        .await
        .expect("a download with a symlink loop must finish");
        assert!(download.is_err(), "mutual={mutual}");
        assert_eq!(std::fs::read_dir(target.path()).unwrap().count(), 0);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn upload_follows_a_link_that_stays_inside_the_folder() {
    let (app, root) = upload_app();
    let home = tempfile::tempdir().unwrap();
    let project = project_beside_secrets(home.path());
    std::os::unix::fs::symlink("a.txt", project.join("alias.txt")).unwrap();

    app.upload(&project, "v1", Path::new("/"), None, false, None)
        .await
        .unwrap();
    let copied = root.path().join("project");
    assert_eq!(std::fs::read(copied.join("alias.txt")).unwrap(), b"alpha");
    assert_eq!(std::fs::read(copied.join("a.txt")).unwrap(), b"alpha");
}

#[cfg(unix)]
#[tokio::test]
async fn upload_of_a_link_to_a_folder_copies_the_folder_under_the_links_name() {
    let (app, root) = upload_app();
    let home = tempfile::tempdir().unwrap();
    let project = project_beside_secrets(home.path());
    let link = home.path().join("shortcut");
    std::os::unix::fs::symlink(&project, &link).unwrap();

    app.upload(&link, "v1", Path::new("/"), None, false, None)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(root.path().join("shortcut").join("a.txt")).unwrap(),
        b"alpha"
    );
    assert!(!root.path().join("shortcut").join("secret.txt").exists());
}

#[tokio::test]
async fn download_copies_a_file_and_a_nested_directory_anywhere() {
    let (app, root) = upload_app();
    nested_docs(root.path());
    let target = tempfile::tempdir().unwrap();

    app.download(
        "v1",
        Path::new("/docs/a.txt"),
        target.path(),
        None,
        false,
        None,
    )
    .await
    .unwrap();
    app.download("v1", Path::new("/docs"), target.path(), None, false, None)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(target.path().join("a.txt")).unwrap(),
        b"alpha"
    );
    assert_eq!(
        std::fs::read(target.path().join("docs").join("sub").join("b.txt")).unwrap(),
        b"bravo-bravo"
    );
}

#[tokio::test]
async fn download_with_a_name_lands_under_that_name() {
    let (app, root) = upload_app();
    nested_docs(root.path());
    let target = tempfile::tempdir().unwrap();

    app.download(
        "v1",
        Path::new("/docs"),
        target.path(),
        Some("copy"),
        false,
        None,
    )
    .await
    .unwrap();
    assert!(
        target
            .path()
            .join("copy")
            .join("sub")
            .join("b.txt")
            .exists()
    );
    assert!(!target.path().join("docs").exists());
}

#[tokio::test]
async fn download_follows_the_same_collision_rules_as_upload() {
    let (app, root) = upload_app();
    nested_docs(root.path());
    let target = tempfile::tempdir().unwrap();
    std::fs::write(target.path().join("a.txt"), b"mine").unwrap();
    std::fs::write(target.path().join("docs"), b"a file").unwrap();
    let a = Path::new("/docs/a.txt");

    let err = app
        .download("v1", a, target.path(), None, false, None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("already exists"), "{err}");
    assert_eq!(std::fs::read(target.path().join("a.txt")).unwrap(), b"mine");

    app.download("v1", a, target.path(), None, true, None)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(target.path().join("a.txt")).unwrap(),
        b"alpha"
    );

    let err = app
        .download("v1", Path::new("/docs"), target.path(), None, true, None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("is a file"), "{err}");
    assert_eq!(
        std::fs::read(target.path().join("docs")).unwrap(),
        b"a file"
    );
}

#[tokio::test]
async fn download_into_a_missing_directory_names_it() {
    let (app, root) = upload_app();
    nested_docs(root.path());
    let target = tempfile::tempdir().unwrap();
    let missing = target.path().join("not-there");

    let err = app
        .download("v1", Path::new("/docs"), &missing, None, false, None)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains(&missing.display().to_string()),
        "{err}"
    );
}

#[tokio::test]
async fn a_download_that_fails_partway_leaves_nothing_behind() {
    let root = tempfile::tempdir().unwrap();
    nested_docs(root.path());
    let app = single_vault_app(no_rename_vault(
        "v1",
        root.path().to_path_buf(),
        Some("b.txt"),
    ));
    let target = tempfile::tempdir().unwrap();

    let result = app
        .download("v1", Path::new("/docs"), target.path(), None, false, None)
        .await;
    assert!(result.is_err());
    assert!(!target.path().join("docs").exists());
}

#[tokio::test]
async fn upload_reports_each_file_and_its_bytes() {
    let (app, _root) = upload_app();
    let elsewhere = tempfile::tempdir().unwrap();
    let docs = nested_docs(elsewhere.path());
    let (progress, events) = recording_progress();

    app.upload(&docs, "v1", Path::new("/"), None, false, Some(&progress))
        .await
        .unwrap();
    assert_eq!(
        per_file(&events.lock().unwrap()),
        vec![
            (PathBuf::from("docs/a.txt"), Some(5), 5),
            (PathBuf::from("docs/sub/b.txt"), Some(11), 11),
        ]
    );
}

#[tokio::test]
async fn download_reports_each_file_under_the_name_it_lands_as() {
    let (app, root) = upload_app();
    nested_docs(root.path());
    let target = tempfile::tempdir().unwrap();
    let (progress, events) = recording_progress();

    app.download(
        "v1",
        Path::new("/docs"),
        target.path(),
        Some("copy"),
        false,
        Some(&progress),
    )
    .await
    .unwrap();
    assert_eq!(
        per_file(&events.lock().unwrap()),
        vec![
            (PathBuf::from("copy/a.txt"), Some(5), 5),
            (PathBuf::from("copy/sub/b.txt"), Some(11), 11),
        ]
    );
}

#[test]
fn upload_and_download_can_run_on_a_spawned_task() {
    // A GUI runs transfers on a runtime's worker threads, which needs the futures to be `Send`.
    fn assert_send<T: Send>(_: T) {}
    let app = make_app(HashMap::new());
    let progress = Progress::new(|_| {});
    let p = Path::new("/");
    assert_send(app.upload(p, "v", p, None, false, Some(&progress)));
    assert_send(app.download("v", p, p, None, false, Some(&progress)));
}

// --- the vault-explicit variants work on a vault that isn't the current one ---

/// Two fs vaults, `here` (current) and `there` (holding `a.txt` = "v1" and `docs/`).
fn two_vault_app() -> (App, tempfile::TempDir, tempfile::TempDir) {
    let here = tempfile::tempdir().unwrap();
    let there = tempfile::tempdir().unwrap();
    std::fs::write(there.path().join("a.txt"), b"v1").unwrap();
    std::fs::create_dir(there.path().join("docs")).unwrap();
    std::fs::write(there.path().join("docs").join("n.txt"), b"").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert(
        "here".to_string(),
        fs_vault("here", here.path().to_path_buf()),
    );
    vaults.insert(
        "there".to_string(),
        fs_vault("there", there.path().to_path_buf()),
    );
    let mut app = make_app(vaults);
    app.select("here".to_string()).unwrap();
    (app, here, there)
}

#[tokio::test]
async fn list_at_lists_a_directory_of_another_vault() {
    let (app, _here, _there) = two_vault_app();
    let names: Vec<String> = app
        .list_at("there", Path::new("/docs"))
        .await
        .unwrap()
        .iter()
        .map(Object::get_name)
        .collect();
    assert_eq!(names, vec!["n.txt".to_string()]);
    assert!(app.list_at("there", Path::new("/missing")).await.is_err());
}

#[tokio::test]
async fn save_edit_in_saves_into_a_vault_that_is_not_current() {
    let (app, here, there) = two_vault_app();
    let opened = app
        .fresh_object_in("there", ObjectId::from("a.txt"))
        .await
        .unwrap();
    let outcome = app
        .save_edit_in("there", &opened, b"edited".to_vec())
        .await
        .unwrap();
    let SaveOutcome::Saved { baseline } = outcome else {
        panic!("the edit should have been saved");
    };
    assert_eq!(baseline.get_meta().unwrap().size, Some(6));
    assert_eq!(
        std::fs::read(there.path().join("a.txt")).unwrap(),
        b"edited"
    );
    assert!(!here.path().join("a.txt").exists());
}

#[tokio::test]
async fn save_edit_in_refuses_when_the_object_changed_while_editing() {
    let (app, _here, there) = two_vault_app();
    let path = there.path().join("a.txt");
    let opened = app
        .fresh_object_in("there", ObjectId::from("a.txt"))
        .await
        .unwrap();
    std::fs::write(&path, b"saved elsewhere in the meantime").unwrap();

    let outcome = app
        .save_edit_in("there", &opened, b"my edit".to_vec())
        .await
        .unwrap();
    assert!(matches!(outcome, SaveOutcome::ChangedMeanwhile));
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"saved elsewhere in the meantime"
    );
}

/// An fs origin whose `get` right after the first `send` signals `blocked` and waits for
/// `release`, so a test can keep a post-write baseline read in flight while another writer
/// tries to take the write gate.
struct BaselineGateOrigin {
    inner: OriginFileSystem,
    arm_after_send: std::sync::atomic::AtomicBool,
    block_next_get: std::sync::atomic::AtomicBool,
    blocked: std::sync::Arc<tokio::sync::Notify>,
    release: std::sync::Arc<tokio::sync::Notify>,
}

#[async_trait::async_trait]
impl nimbus_vault::origin::Origin for BaselineGateOrigin {
    async fn fetch(&self, id: &ObjectId) -> nimbus_vault::VaultResult<ByteStream> {
        self.inner.fetch(id).await
    }
    async fn list(&self, id: &ObjectId) -> nimbus_vault::VaultResult<Vec<Object>> {
        self.inner.list(id).await
    }
    async fn get(&self, id: &ObjectId) -> nimbus_vault::VaultResult<Object> {
        if self
            .block_next_get
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            self.blocked.notify_one();
            self.release.notified().await;
        }
        self.inner.get(id).await
    }
    async fn put(
        &self,
        object: &mut Object,
        destination: &ObjectId,
    ) -> nimbus_vault::VaultResult<Object> {
        self.inner.put(object, destination).await
    }
    async fn send(&self, object: &Object, payload: ByteStream) -> nimbus_vault::VaultResult<()> {
        self.inner.send(object, payload).await?;
        if self
            .arm_after_send
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            self.block_next_get
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        Ok(())
    }
    async fn delete(&self, id: &ObjectId) -> nimbus_vault::VaultResult<()> {
        self.inner.delete(id).await
    }
}

#[tokio::test]
async fn save_edit_in_reads_its_baseline_while_still_holding_the_write_gate() {
    use std::sync::atomic::AtomicBool;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("a.txt"), b"v0").unwrap();
    let blocked = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let origin = BaselineGateOrigin {
        inner: OriginFileSystem::new(root.clone()),
        arm_after_send: AtomicBool::new(true),
        block_next_get: AtomicBool::new(false),
        blocked: blocked.clone(),
        release: release.clone(),
    };
    let vault = Vault::from_parts("v".to_string(), Arc::new(origin), ObjectId::from("")).unwrap();
    let app = single_vault_app(vault);
    let handle = app.handle();
    let id = ObjectId::from("a.txt");
    let vault = handle.bind("v").unwrap();
    let opened = handle.fresh_object_in(&vault, id.clone()).await.unwrap();

    let saving = tokio::spawn({
        let handle = handle.clone();
        let vault = vault.clone();
        let opened = opened.clone();
        async move { handle.save_edit_in(&vault, &opened, b"aaa".to_vec()).await }
    });
    tokio::time::timeout(std::time::Duration::from_secs(2), blocked.notified())
        .await
        .expect("save_edit_in must read the baseline before releasing the write gate");

    let mut other = tokio::spawn({
        let handle = handle.clone();
        let vault = vault.clone();
        let id = id.clone();
        async move {
            handle
                .write_object_bytes_in(&vault, id, b"bb".to_vec())
                .await
        }
    });
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut other)
            .await
            .is_err(),
        "another write must wait while the baseline is read"
    );

    release.notify_one();
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(2), saving)
        .await
        .expect("the save should finish")
        .unwrap()
        .unwrap();
    let SaveOutcome::Saved { baseline } = outcome else {
        panic!("the save should have written the edit");
    };
    assert_eq!(
        baseline.get_meta().unwrap().size,
        Some(3),
        "the baseline describes this writer's contents"
    );
    let written = tokio::time::timeout(std::time::Duration::from_secs(2), other)
        .await
        .expect("the second write should finish")
        .unwrap()
        .unwrap();
    assert_eq!(written.get_meta().unwrap().size, Some(2));
    assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"bb");
}

#[tokio::test]
async fn write_object_bytes_in_writes_into_a_vault_that_is_not_current() {
    let (app, _here, there) = two_vault_app();
    app.write_object_bytes_in("there", ObjectId::from("a.txt"), b"new".to_vec())
        .await
        .unwrap();
    assert_eq!(std::fs::read(there.path().join("a.txt")).unwrap(), b"new");
    assert!(
        app.write_object_bytes_in("missing", ObjectId::from("a.txt"), Vec::new())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn reinserting_a_vault_under_the_same_name_refuses_old_bindings() {
    let old_root = tempfile::tempdir().unwrap();
    std::fs::write(old_root.path().join("old.txt"), b"old").unwrap();
    let app = single_vault_app(fs_vault("v1", old_root.path().to_path_buf()));
    let handle = app.handle();
    let old = handle.bind("v1").unwrap();

    let new_root = tempfile::tempdir().unwrap();
    std::fs::write(new_root.path().join("new.txt"), b"new").unwrap();
    // Reloading a vault under an already-registered name inserts a fresh registration id.
    app.shared
        .insert_vault("v1".into(), fs_vault("v1", new_root.path().to_path_buf()));

    let new = handle.bind("v1").unwrap();
    assert_ne!(
        old, new,
        "reinserting a name must issue a fresh registration id"
    );
    let stale = handle
        .delete(&old, Path::new("/old.txt"), false)
        .await
        .unwrap_err();
    assert!(is_stale_registration(&stale), "{stale:#}");
    assert!(old_root.path().join("old.txt").is_file());

    let names: Vec<String> = handle
        .list_at(&new, Path::new("/"))
        .await
        .unwrap()
        .iter()
        .map(|object| object.get_name().to_string())
        .collect();
    assert_eq!(names, vec!["new.txt".to_string()]);
    let missing = handle
        .list_at(&new, Path::new("/missing"))
        .await
        .unwrap_err();
    assert!(!is_stale_registration(&missing), "{missing:#}");
}

#[tokio::test]
async fn stale_registration_name_returns_the_exact_name_including_apostrophes() {
    let old_root = tempfile::tempdir().unwrap();
    let new_root = tempfile::tempdir().unwrap();
    let name = "O'Brien";
    let app = single_vault_app(fs_vault(name, old_root.path().to_path_buf()));
    let handle = app.handle();
    let old = handle.bind(name).unwrap();
    app.shared.insert_vault(
        name.to_string(),
        fs_vault(name, new_root.path().to_path_buf()),
    );

    let error = handle
        .delete(&old, Path::new("/missing.txt"), false)
        .await
        .unwrap_err();
    assert!(is_stale_registration(&error), "{error:#}");
    assert_eq!(stale_registration_name(&error), Some(name));

    let missing = handle.bind("missing").unwrap_err();
    assert!(!is_stale_registration(&missing));
    assert_eq!(stale_registration_name(&missing), None);
}

// --- regression: a copy into its own subtree copies a snapshot and terminates ---

/// Every vault file under `dir`, relative to it, sorted, ignoring the fs origin's hidden
/// content-hash sidecar cache (`.nimbus-hash.<name>`).
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(at) = pending.pop() {
        for entry in std::fs::read_dir(&at).unwrap() {
            let entry = entry.unwrap();
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(".nimbus-hash.")
            {
                continue;
            }
            let path = entry.path();
            match path.is_dir() {
                true => pending.push(path),
                false => found.push(path.strip_prefix(dir).unwrap().to_path_buf()),
            }
        }
    }
    found.sort();
    found
}

#[tokio::test]
async fn uploading_a_folder_into_its_own_subdirectory_copies_it_once() {
    // The vault is rooted around the folder, so the upload writes into the very tree it reads:
    // copying while listing would find its own copy under `sub` and nest until the path got
    // too long.
    let root = tempfile::tempdir().unwrap();
    let docs = nested_docs(root.path());
    let app = single_vault_app(fs_vault("v1", root.path().to_path_buf()));

    app.upload(&docs, "v1", Path::new("/docs/sub"), None, false, None)
        .await
        .unwrap();
    assert_eq!(
        files_under(&docs),
        ["a.txt", "sub/b.txt", "sub/docs/a.txt", "sub/docs/sub/b.txt"]
            .map(PathBuf::from)
            .to_vec()
    );
}

#[tokio::test]
async fn downloading_a_folder_into_its_own_subdirectory_copies_it_once() {
    let root = tempfile::tempdir().unwrap();
    let docs = nested_docs(root.path());
    let app = single_vault_app(fs_vault("v1", root.path().to_path_buf()));

    app.download(
        "v1",
        Path::new("/docs"),
        &docs.join("sub"),
        None,
        false,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        files_under(&docs),
        ["a.txt", "sub/b.txt", "sub/docs/a.txt", "sub/docs/sub/b.txt"]
            .map(PathBuf::from)
            .to_vec()
    );
}

#[tokio::test]
async fn the_total_is_reported_once_before_the_first_file() {
    let (app, root) = upload_app();
    nested_docs(root.path());
    let target = tempfile::tempdir().unwrap();
    let (progress, events) = recording_progress();

    app.download(
        "v1",
        Path::new("/docs"),
        target.path(),
        None,
        false,
        Some(&progress),
    )
    .await
    .unwrap();
    let events = events.lock().unwrap();
    assert_eq!(
        events.first(),
        Some(&TransferEvent::Total {
            files: 2,
            bytes: Some(16)
        })
    );
    let totals = events
        .iter()
        .filter(|e| matches!(e, TransferEvent::Total { .. }))
        .count();
    assert_eq!(totals, 1);
}

#[test]
fn a_total_with_any_unknown_size_has_no_byte_count() {
    let leaf = |name: &str, size: Option<u64>| {
        let mut meta = Metadata::new();
        if let Some(size) = size {
            meta.set_size(size);
        }
        Snapshot {
            object: Object::Leaf {
                name: name.to_string(),
                id: ObjectId::from(name),
                meta,
            },
            children: Vec::new(),
        }
    };
    let dir = |children| Snapshot {
        object: Object::Branch {
            name: "d".to_string(),
            id: ObjectId::from("d"),
            meta: Metadata::new(),
            children: None,
        },
        children,
    };
    let known = dir(vec![leaf("a", Some(3)), dir(vec![leaf("b", Some(4))])]);
    assert_eq!(known.totals(), (2, Some(7)));
    let unknown = dir(vec![leaf("a", Some(3)), dir(vec![leaf("b", None)])]);
    assert_eq!(unknown.totals(), (2, None));
    assert_eq!(dir(Vec::new()).totals(), (0, Some(0)));
}

#[tokio::test]
async fn a_bounded_file_read_leaves_the_session_location_alone() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("preview.txt"), b"abc").unwrap();
    let app = make_app(HashMap::from([(
        "pictures".into(),
        fs_vault("pictures", root.path().to_path_buf()),
    )]));
    let file = Path::new("/preview.txt");
    assert_eq!(
        app.read_file_at_most("pictures", file, 3).await.unwrap(),
        Some(b"abc".to_vec())
    );
    assert_eq!(
        app.read_file_at_most("pictures", file, 2).await.unwrap(),
        None
    );
    assert_eq!(
        app.read_file_at_most("pictures", Path::new("/"), 3)
            .await
            .unwrap(),
        None
    );
    assert_eq!(app.current_vault(), None);
}

// --- content-hash conflict detection through App sync ---

fn sync_app(local_root: &Path, target_root: &Path) -> App {
    let mut vaults = HashMap::new();
    vaults.insert(
        LOCAL_VAULT_NAME.to_string(),
        fs_vault(LOCAL_VAULT_NAME, local_root.to_path_buf()),
    );
    vaults.insert("v1".to_string(), fs_vault("v1", target_root.to_path_buf()));
    make_app(vaults)
}

fn set_file_mtime(path: &Path, when: std::time::SystemTime) {
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(when)
        .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn push_copies_a_content_change_with_the_same_size_and_mtime() {
    let local_root = tempfile::tempdir().unwrap();
    let target_root = tempfile::tempdir().unwrap();
    let local_path = local_root.path().join("a.txt");
    std::fs::write(&local_path, b"aaaa").unwrap();
    let mut app = sync_app(local_root.path(), target_root.path());

    let first = app.push_with(Some("v1".to_string()), false).await.unwrap();
    assert_eq!(first.copied.len(), 1, "{first:?}");
    let original = std::fs::metadata(&local_path).unwrap().modified().unwrap();

    std::fs::write(&local_path, b"bbbb").unwrap();
    set_file_mtime(&local_path, original);

    let second = app.push_with(Some("v1".to_string()), false).await.unwrap();
    assert_eq!(second.copied.len(), 1, "{second:?}");
    assert!(second.conflicts.is_empty(), "{second:?}");
    assert_eq!(
        std::fs::read(target_root.path().join("a.txt")).unwrap(),
        b"bbbb"
    );
}

#[tokio::test]
async fn push_and_pull_treat_same_content_with_different_mtime_as_unchanged() {
    let local_root = tempfile::tempdir().unwrap();
    let target_root = tempfile::tempdir().unwrap();
    let local_path = local_root.path().join("a.txt");
    let target_path = target_root.path().join("a.txt");
    std::fs::write(&local_path, b"same").unwrap();
    let mut app = sync_app(local_root.path(), target_root.path());

    let first = app.push_with(Some("v1".to_string()), false).await.unwrap();
    assert_eq!(first.copied.len(), 1, "{first:?}");
    let original = std::fs::metadata(&local_path).unwrap().modified().unwrap();

    // A newer source mtime with identical bytes must not trigger a copy or conflict.
    set_file_mtime(&local_path, original + std::time::Duration::from_secs(60));
    let second = app.push_with(Some("v1".to_string()), false).await.unwrap();
    assert!(second.copied.is_empty(), "{second:?}");
    assert_eq!(second.unchanged, 1);
    assert!(second.conflicts.is_empty(), "{second:?}");

    // And the mirror image on pull: a newer remote mtime with identical bytes is unchanged.
    let target_time = std::fs::metadata(&target_path).unwrap().modified().unwrap();
    set_file_mtime(
        &target_path,
        target_time + std::time::Duration::from_secs(120),
    );
    let pulled = app.pull_with(Some("v1".to_string()), false).await.unwrap();
    assert!(pulled.copied.is_empty(), "{pulled:?}");
    assert_eq!(pulled.unchanged, 1);
    assert!(pulled.conflicts.is_empty(), "{pulled:?}");
    assert_eq!(std::fs::read(&local_path).unwrap(), b"same");
}

#[tokio::test]
async fn a_newer_destination_with_different_content_is_a_conflict_until_forced() {
    let local_root = tempfile::tempdir().unwrap();
    let target_root = tempfile::tempdir().unwrap();
    let local_path = local_root.path().join("a.txt");
    let target_path = target_root.path().join("a.txt");
    std::fs::write(&local_path, b"local1").unwrap();
    let mut app = sync_app(local_root.path(), target_root.path());

    app.push_with(Some("v1".to_string()), false).await.unwrap();
    let original = std::fs::metadata(&local_path).unwrap().modified().unwrap();
    std::fs::write(&target_path, b"remote2").unwrap();
    set_file_mtime(&target_path, original + std::time::Duration::from_secs(120));

    let conflicted = app.push_with(Some("v1".to_string()), false).await.unwrap();
    assert!(conflicted.copied.is_empty(), "{conflicted:?}");
    assert_eq!(conflicted.conflicts.len(), 1, "{conflicted:?}");
    assert!(conflicted.conflicts[0].can_force);
    assert!(
        conflicted.conflicts[0]
            .reason
            .contains("newer at the destination"),
        "{conflicted:?}"
    );
    assert_eq!(std::fs::read(&target_path).unwrap(), b"remote2");

    let forced = app.push_with(Some("v1".to_string()), true).await.unwrap();
    assert_eq!(forced.copied.len(), 1, "{forced:?}");
    assert!(forced.conflicts.is_empty(), "{forced:?}");
    assert_eq!(std::fs::read(&target_path).unwrap(), b"local1");
}

#[tokio::test]
async fn writing_new_bytes_clears_a_stale_hash_and_repeat_sync_is_idempotent() {
    let local_root = tempfile::tempdir().unwrap();
    let target_root = tempfile::tempdir().unwrap();
    std::fs::write(local_root.path().join("a.txt"), b"v0").unwrap();
    let mut app = sync_app(local_root.path(), target_root.path());

    app.push_with(Some("v1".to_string()), false).await.unwrap();
    app.write_object_bytes_in(LOCAL_VAULT_NAME, ObjectId::from("a.txt"), b"v1".to_vec())
        .await
        .unwrap();

    let pushed = app.push_with(Some("v1".to_string()), false).await.unwrap();
    assert_eq!(pushed.copied.len(), 1, "{pushed:?}");
    assert_eq!(
        std::fs::read(target_root.path().join("a.txt")).unwrap(),
        b"v1"
    );
    let v1 = app.bind("v1").unwrap();
    let meta = app
        .handle()
        .fresh_object_in(&v1, ObjectId::from("a.txt"))
        .await
        .unwrap()
        .get_meta()
        .unwrap();
    assert_eq!(
        meta.content_hash.as_deref(),
        Some(nimbus_vault::content_hash::sha256_hex(b"v1").as_str())
    );

    let repeated = app.push_with(Some("v1".to_string()), false).await.unwrap();
    assert!(repeated.copied.is_empty(), "{repeated:?}");
    assert_eq!(repeated.unchanged, 1);
    assert!(repeated.conflicts.is_empty(), "{repeated:?}");
}

#[cfg(unix)]
#[tokio::test]
async fn save_edit_detects_a_same_size_same_mtime_change_when_hashes_are_known() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("a.txt");
    std::fs::write(&path, b"aaaa").unwrap();
    let mut app = single_vault_app(fs_vault("v1", root.path().to_path_buf()));
    app.select("v1".to_string()).unwrap();
    let opened = app.fresh_object(ObjectId::from("a.txt")).await.unwrap();
    assert!(opened.get_meta().unwrap().content_hash.is_some());
    let original = std::fs::metadata(&path).unwrap().modified().unwrap();

    std::fs::write(&path, b"bbbb").unwrap();
    set_file_mtime(&path, original);
    let outcome = app.save_edit(&opened, b"my edit".to_vec()).await.unwrap();
    assert!(
        matches!(outcome, SaveOutcome::ChangedMeanwhile),
        "{outcome:?}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"bbbb");
}

/// Wraps an fs origin and labels every leaf's metadata with a different content type and extra
/// value, without changing its content hash or bytes. Used to exercise sync's equal-hash rule
/// when two origins report different non-content metadata for the same file.
struct TaggedMetadataOrigin {
    inner: OriginFileSystem,
}

impl TaggedMetadataOrigin {
    fn tag(&self, mut object: Object) -> Object {
        if let Object::Leaf { meta, .. } = &mut object {
            meta.content_type = Some("text/plain".to_string());
            meta.add_extra("origin".to_string(), "tagged".to_string());
        }
        object
    }
}

#[async_trait::async_trait]
impl nimbus_vault::origin::Origin for TaggedMetadataOrigin {
    async fn fetch(&self, id: &ObjectId) -> nimbus_vault::VaultResult<ByteStream> {
        self.inner.fetch(id).await
    }
    async fn list(&self, id: &ObjectId) -> nimbus_vault::VaultResult<Vec<Object>> {
        Ok(self
            .inner
            .list(id)
            .await?
            .into_iter()
            .map(|object| self.tag(object))
            .collect())
    }
    async fn get(&self, id: &ObjectId) -> nimbus_vault::VaultResult<Object> {
        Ok(self.tag(self.inner.get(id).await?))
    }
    async fn put(
        &self,
        object: &mut Object,
        destination: &ObjectId,
    ) -> nimbus_vault::VaultResult<Object> {
        self.inner.put(object, destination).await
    }
    async fn send(&self, object: &Object, payload: ByteStream) -> nimbus_vault::VaultResult<()> {
        self.inner.send(object, payload).await
    }
    async fn delete(&self, id: &ObjectId) -> nimbus_vault::VaultResult<()> {
        self.inner.delete(id).await
    }
}

fn tagged_vault(name: &str, root: PathBuf) -> Vault {
    let origin = TaggedMetadataOrigin {
        inner: OriginFileSystem::new(root),
    };
    Vault::from_parts(name.to_string(), Arc::new(origin), ObjectId::from("")).unwrap()
}

#[tokio::test]
async fn push_and_pull_treat_equal_hashes_as_unchanged_despite_different_content_type_and_extra() {
    let local_root = tempfile::tempdir().unwrap();
    let target_root = tempfile::tempdir().unwrap();
    std::fs::write(local_root.path().join("a.txt"), b"same bytes").unwrap();
    let mut vaults = HashMap::new();
    vaults.insert(
        LOCAL_VAULT_NAME.to_string(),
        fs_vault(LOCAL_VAULT_NAME, local_root.path().to_path_buf()),
    );
    vaults.insert(
        "v1".to_string(),
        tagged_vault("v1", target_root.path().to_path_buf()),
    );
    let mut app = make_app(vaults);

    let first = app.push_with(Some("v1".to_string()), false).await.unwrap();
    assert_eq!(first.copied.len(), 1, "{first:?}");
    let local = app.bind(LOCAL_VAULT_NAME).unwrap();
    let v1 = app.bind("v1").unwrap();
    let local_meta = app
        .handle()
        .fresh_object_in(&local, ObjectId::from("a.txt"))
        .await
        .unwrap()
        .get_meta()
        .unwrap();
    let target_meta = app
        .handle()
        .fresh_object_in(&v1, ObjectId::from("a.txt"))
        .await
        .unwrap()
        .get_meta()
        .unwrap();
    assert_eq!(local_meta.content_type, None);
    assert!(local_meta.extra.is_empty());
    assert_eq!(target_meta.content_type.as_deref(), Some("text/plain"));
    assert_eq!(
        target_meta.extra.get("origin").map(String::as_str),
        Some("tagged")
    );
    assert_eq!(local_meta.content_hash, target_meta.content_hash);
    assert!(local_meta.content_hash.is_some());

    let second = app.push_with(Some("v1".to_string()), false).await.unwrap();
    assert!(second.copied.is_empty(), "{second:?}");
    assert_eq!(second.unchanged, 1);
    assert!(second.conflicts.is_empty(), "{second:?}");

    // Pull has the tagged origin as the source, so the same-hash rule is exercised in reverse.
    let pull_local = tempfile::tempdir().unwrap();
    let mut vaults = HashMap::new();
    vaults.insert(
        LOCAL_VAULT_NAME.to_string(),
        fs_vault(LOCAL_VAULT_NAME, pull_local.path().to_path_buf()),
    );
    vaults.insert(
        "v1".to_string(),
        tagged_vault("v1", target_root.path().to_path_buf()),
    );
    let mut app = make_app(vaults);
    let first_pull = app.pull_with(Some("v1".to_string()), false).await.unwrap();
    assert_eq!(first_pull.copied.len(), 1, "{first_pull:?}");
    let second_pull = app.pull_with(Some("v1".to_string()), false).await.unwrap();
    assert!(second_pull.copied.is_empty(), "{second_pull:?}");
    assert_eq!(second_pull.unchanged, 1);
    assert!(second_pull.conflicts.is_empty(), "{second_pull:?}");
    assert_eq!(
        std::fs::read(pull_local.path().join("a.txt")).unwrap(),
        b"same bytes"
    );
}

// --- syncs bound to a replaced registration refuse instead of retargeting ---

#[tokio::test]
async fn a_queued_push_refuses_after_the_peer_is_forgotten_and_readded() {
    let dir = tempfile::tempdir().unwrap();
    let local_root = dir.path().join("local");
    let old_root = dir.path().join("old");
    std::fs::create_dir(&local_root).unwrap();
    std::fs::create_dir(&old_root).unwrap();
    std::fs::write(local_root.join("file.txt"), b"content").unwrap();
    let new_cfg = write_vault_config(dir.path(), "new.toml", "peer");
    let new_root = dir.path().join("new.toml-data");
    let mut app = make_app(HashMap::from([
        (
            LOCAL_VAULT_NAME.to_string(),
            fs_vault(LOCAL_VAULT_NAME, local_root),
        ),
        ("peer".to_string(), fs_vault("peer", old_root.clone())),
    ]));
    app.state_path = dir.path().join("session.toml");
    let handle = app.handle();
    let peer = handle.bind("peer").unwrap();
    let local = handle.bind(LOCAL_VAULT_NAME).unwrap();
    let gate = handle.lock_writes().await;
    let pushing = {
        let handle = handle.clone();
        tokio::spawn(async move { handle.push_vault_with(&peer, &local, false).await })
    };
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    app.forget_vault("peer".into()).unwrap();
    app.register_vault(new_cfg).unwrap();
    drop(gate);
    let error = pushing.await.unwrap().unwrap_err();
    assert!(is_stale_registration(&error), "{error:#}");
    assert!(
        !old_root.join("file.txt").exists(),
        "the stale push must not act on the original vault either"
    );
    assert!(
        !new_root.join("file.txt").exists(),
        "the stale push must not act on the vault that later reused the name"
    );
}

#[tokio::test]
async fn a_queued_pull_refuses_after_the_peer_is_forgotten_and_readded() {
    let dir = tempfile::tempdir().unwrap();
    let local_root = dir.path().join("local");
    let old_root = dir.path().join("old");
    std::fs::create_dir(&local_root).unwrap();
    std::fs::create_dir(&old_root).unwrap();
    std::fs::write(old_root.join("from-old.txt"), b"old").unwrap();
    let new_cfg = write_vault_config(dir.path(), "new.toml", "peer");
    let new_root = dir.path().join("new.toml-data");
    std::fs::write(new_root.join("from-new.txt"), b"new").unwrap();
    let mut app = make_app(HashMap::from([
        (
            LOCAL_VAULT_NAME.to_string(),
            fs_vault(LOCAL_VAULT_NAME, local_root.clone()),
        ),
        ("peer".to_string(), fs_vault("peer", old_root.clone())),
    ]));
    app.state_path = dir.path().join("session.toml");
    let handle = app.handle();
    let peer = handle.bind("peer").unwrap();
    let local = handle.bind(LOCAL_VAULT_NAME).unwrap();
    let gate = handle.lock_writes().await;
    let pulling = {
        let handle = handle.clone();
        tokio::spawn(async move { handle.pull_vault_with(&peer, &local, false).await })
    };
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    app.forget_vault("peer".into()).unwrap();
    app.register_vault(new_cfg).unwrap();
    drop(gate);
    let error = pulling.await.unwrap().unwrap_err();
    assert!(is_stale_registration(&error), "{error:#}");
    assert_eq!(
        std::fs::read(old_root.join("from-old.txt")).unwrap(),
        b"old"
    );
    assert!(!local_root.join("from-old.txt").exists());
    assert!(!local_root.join("from-new.txt").exists());
}
