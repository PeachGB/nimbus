use super::*;
use nimbus_vault::{
    VaultResult,
    config::{OriginConfig, VaultConfig},
    object::{Object, ObjectId},
    origin::{ByteStream, Origin, fs::OriginFileSystem},
    vault::Vault,
};
use std::{sync::Arc, time::Duration};
use tokio::sync::Notify;

// --- identity validation ---

#[test]
fn ordinary_identity_names_are_accepted() {
    for name in ["alice", "bob-1", "team_lead", "alice.smith", "A1"] {
        validate_identity(name).unwrap_or_else(|e| panic!("{name}: {e}"));
    }
}

#[test]
fn identities_that_could_escape_the_users_directory_are_rejected() {
    for name in [
        "",
        ".",
        "..",
        "../alice",
        "alice/../bob",
        "alice/bob",
        "alice\\bob",
        "alice\0bob",
        "/alice",
        "C:",
        "ali ce",
        "álice",
        "-alice",
    ] {
        assert!(
            validate_identity(name).is_err(),
            "{name:?} should have been rejected"
        );
    }
}

#[test]
fn identities_that_are_unsafe_file_names_on_windows_are_rejected() {
    for name in ["con", "NUL", "com1", "lpt9.txt", "alice."] {
        assert!(
            validate_identity(name).is_err(),
            "{name:?} should have been rejected"
        );
    }
    let too_long = "a".repeat(MAX_IDENTITY_LEN + 1);
    assert!(validate_identity(&too_long).is_err());
}

// --- session manager ---

fn vault_config(dir: &Path, name: &str) -> PathBuf {
    let root = dir.join(format!("{name}-data"));
    std::fs::create_dir_all(&root).unwrap();
    let path = dir.join(format!("{name}.toml"));
    VaultConfig::new(
        name.to_string(),
        ObjectId::default(),
        OriginConfig::Fs { root },
    )
    .save_new(&path)
    .unwrap();
    path
}

#[test]
fn each_identity_gets_its_own_state_file_and_local_vault() {
    let dir = tempfile::tempdir().unwrap();
    let manager = SessionManager::new(dir.path().join("users"));

    let alice = manager.session("alice", &[]).unwrap();
    let bob = manager.session("bob", &[]).unwrap();

    assert_eq!(
        alice.state_path(),
        dir.path().join("users/alice/session.toml")
    );
    assert_eq!(bob.state_path(), dir.path().join("users/bob/session.toml"));
    assert_eq!(alice.local_root(), dir.path().join("users/alice/local"));
    assert_ne!(alice.local_root(), bob.local_root());
    assert!(alice.local_root().is_dir());
    assert!(bob.local_root().is_dir());
    assert_ne!(Arc::as_ptr(&alice), Arc::as_ptr(&bob));
    assert_eq!(manager.identities(), ["alice", "bob"]);
}

#[tokio::test]
async fn a_users_local_vault_is_rooted_at_their_private_directory_not_home() {
    let dir = tempfile::tempdir().unwrap();
    let manager = SessionManager::new(dir.path().join("users"));
    let alice = manager.session("alice", &[]).unwrap();

    let app = alice.lock().await;
    assert_eq!(app.vault_names(), ["LOCAL"]);
    assert_eq!(
        app.local_vault_directory(alice.local_root()).unwrap(),
        PathBuf::from("/")
    );
    // A path outside the user's own directory is refused, even if it exists.
    let outside = tempfile::tempdir().unwrap();
    assert!(app.local_vault_directory(outside.path()).is_err());
    // The session was built from explicit grants, so saving writes only this user's state.
    drop(app);
    let mut app = alice.lock().await;
    app.select("LOCAL".to_string()).unwrap();
    app.save().unwrap();
    assert!(alice.state_path().is_file());
    assert!(!bob_state_path(dir.path()).exists());
}

fn bob_state_path(root: &Path) -> PathBuf {
    root.join("users/bob/session.toml")
}

#[tokio::test]
async fn only_granted_vaults_are_opened_in_an_identitys_session() {
    let dir = tempfile::tempdir().unwrap();
    let notes = vault_config(dir.path(), "notes");
    let secrets = vault_config(dir.path(), "secrets");
    let manager = SessionManager::new(dir.path().join("users"));

    let alice = manager
        .session("alice", std::slice::from_ref(&notes))
        .unwrap();
    let bob = manager.session("bob", &[notes, secrets]).unwrap();

    let alice_names = alice.lock().await.vault_names();
    let bob_names = bob.lock().await.vault_names();
    assert_eq!(alice_names, ["LOCAL", "notes"]);
    assert_eq!(bob_names, ["LOCAL", "notes", "secrets"]);
}

#[test]
fn opening_an_existing_identity_again_returns_the_same_session() {
    let dir = tempfile::tempdir().unwrap();
    let manager = SessionManager::new(dir.path().join("users"));
    let first = manager.session("alice", &[]).unwrap();
    let again = manager.session("alice", &[]).unwrap();
    assert!(Arc::ptr_eq(&first, &again), "one session per identity");
}

#[test]
fn case_differing_identities_are_refused_and_create_no_directory() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("users");
    let manager = SessionManager::new(root.clone());
    let alice = manager.session("Alice", &[]).unwrap();

    let error = manager.session("alice", &[]).unwrap_err();
    assert!(
        error.to_string().contains("differs only in case"),
        "{error}"
    );
    assert!(
        manager.user_dir("alice").is_err(),
        "user_dir must refuse the same collision"
    );
    assert_eq!(manager.identities(), ["Alice"]);
    assert_eq!(
        std::fs::read_dir(&root).unwrap().count(),
        1,
        "no directory is created for the rejected identity"
    );

    let again = manager.session("Alice", &[]).unwrap();
    assert!(
        Arc::ptr_eq(&alice, &again),
        "the exact same spelling still reuses the session"
    );
}

#[test]
fn a_new_manager_refuses_a_case_colliding_identity_from_an_existing_directory() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("users");
    let first = SessionManager::new(root.clone())
        .session("Alice", &[])
        .unwrap();
    drop(first);

    let second = SessionManager::new(root.clone());
    let error = second.session("alice", &[]).unwrap_err();
    assert!(
        error.to_string().contains("differs only in case"),
        "{error}"
    );
    assert_eq!(
        std::fs::read_dir(&root).unwrap().count(),
        1,
        "no directory is created for the rejected identity"
    );

    // The identity's own exact spelling still reopens its existing directory.
    let reopened = second.session("Alice", &[]).unwrap();
    assert_eq!(reopened.identity(), "Alice");
    assert_eq!(reopened.state_path(), root.join("Alice/session.toml"));
}

#[test]
fn the_special_default_identities_still_work_and_refuse_case_variants() {
    for identity in ["anonymous", "bearer"] {
        let dir = tempfile::tempdir().unwrap();
        let manager = SessionManager::new(dir.path().join("users"));
        let session = manager.session(identity, &[]).unwrap();
        assert_eq!(session.identity(), identity);
        let variant = identity.to_ascii_uppercase();
        assert!(
            manager.session(&variant, &[]).is_err(),
            "case variant {variant:?} must collide with {identity:?}"
        );
    }
}

#[test]
fn an_invalid_identity_is_rejected_before_any_directory_is_created() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("users");
    let manager = SessionManager::new(root.clone());
    let error = match manager.session("../escape", &[]) {
        Ok(_) => panic!("a traversal identity must be refused"),
        Err(e) => e,
    };
    assert!(error.to_string().contains("start"), "{error}");
    assert!(!dir.path().join("escape").exists());
    assert!(!root.exists());
}

#[tokio::test]
async fn one_identitys_lock_does_not_block_another() {
    let dir = tempfile::tempdir().unwrap();
    let manager = SessionManager::new(dir.path().join("users"));
    let alice = manager.session("alice", &[]).unwrap();
    let bob = manager.session("bob", &[]).unwrap();

    let _alice_lock = alice.lock().await;
    // Bob's session has its own lock, so it is immediately available.
    let bob_app = tokio::time::timeout(Duration::from_millis(500), bob.lock())
        .await
        .expect("bob must not wait for alice's lock");
    assert_eq!(bob_app.vault_names(), ["LOCAL"]);
}

// --- concurrency: reads do not wait behind a running transfer ---

/// An fs origin whose `send` signals `started` and then waits for `release`, so a transfer can
/// be held inside its write while a test lists another vault.
struct SlowOrigin {
    inner: OriginFileSystem,
    started: Arc<Notify>,
    release: Arc<Notify>,
}

#[async_trait::async_trait]
impl Origin for SlowOrigin {
    async fn fetch(&self, id: &ObjectId) -> VaultResult<ByteStream> {
        self.inner.fetch(id).await
    }
    async fn list(&self, id: &ObjectId) -> VaultResult<Vec<Object>> {
        self.inner.list(id).await
    }
    async fn get(&self, id: &ObjectId) -> VaultResult<Object> {
        self.inner.get(id).await
    }
    async fn put(&self, object: &mut Object, destination: &ObjectId) -> VaultResult<Object> {
        self.inner.put(object, destination).await
    }
    async fn send(&self, object: &Object, payload: ByteStream) -> VaultResult<()> {
        self.started.notify_one();
        self.release.notified().await;
        self.inner.send(object, payload).await
    }
    async fn delete(&self, id: &ObjectId) -> VaultResult<()> {
        self.inner.delete(id).await
    }
}

fn slow_vault(name: &str, root: &Path) -> (Vault, Arc<Notify>, Arc<Notify>) {
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let origin = SlowOrigin {
        inner: OriginFileSystem::new(root.to_path_buf()),
        started: started.clone(),
        release: release.clone(),
    };
    let vault = Vault::from_parts(name.to_string(), Arc::new(origin), ObjectId::from("")).unwrap();
    (vault, started, release)
}

fn fs_vault(name: &str, root: &Path) -> Vault {
    Vault::from_parts(
        name.to_string(),
        Arc::new(OriginFileSystem::new(root.to_path_buf())),
        ObjectId::from(""),
    )
    .unwrap()
}

#[tokio::test]
async fn listing_and_reading_do_not_wait_behind_a_blocked_transfer() {
    let source_dir = tempfile::tempdir().unwrap();
    let dest_dir = tempfile::tempdir().unwrap();
    std::fs::write(source_dir.path().join("notes.txt"), b"hello").unwrap();
    let (slow, started, release) = slow_vault("slow", dest_dir.path());
    let app = App::with_vaults(
        tempfile::tempdir().unwrap().path().join("session.toml"),
        vec![fs_vault("source", source_dir.path()), slow],
    )
    .unwrap();
    let handle = app.handle();
    let source = handle.bind("source").unwrap();
    let slow = handle.bind("slow").unwrap();

    let transfer = {
        let handle = handle.clone();
        let source = source.clone();
        let slow = slow.clone();
        tokio::spawn(async move {
            handle
                .transfer_to(
                    (&source, Path::new("/notes.txt")),
                    (&slow, Path::new("/"), "notes.txt"),
                    crate::app::TransferMode::Copy,
                    false,
                    None,
                )
                .await
        })
    };
    started.notified().await;

    // The transfer is mid-write, holding the per-user write gate. Listing and reading another
    // vault through the handle must not wait for it.
    let listed = tokio::time::timeout(
        Duration::from_millis(500),
        handle.list_at(&source, Path::new("/")),
    )
    .await
    .expect("listing must not wait for the transfer")
    .unwrap();
    assert_eq!(
        listed.iter().map(Object::get_name).collect::<Vec<_>>(),
        ["notes.txt"]
    );
    let bytes = tokio::time::timeout(
        Duration::from_millis(500),
        handle.read_file_at_most(&source, Path::new("/notes.txt"), 1024),
    )
    .await
    .expect("reading must not wait for the transfer")
    .unwrap()
    .unwrap();
    assert_eq!(bytes, b"hello");

    release.notify_one();
    tokio::time::timeout(Duration::from_secs(2), transfer)
        .await
        .expect("the released transfer should finish")
        .unwrap()
        .unwrap();
    assert_eq!(
        std::fs::read(dest_dir.path().join("notes.txt")).unwrap(),
        b"hello"
    );
}

#[tokio::test]
async fn a_users_saved_position_comes_back_on_the_next_session() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("users");
    let notes = vault_config(dir.path(), "notes");
    std::fs::create_dir_all(dir.path().join("notes-data/docs")).unwrap();
    let first = SessionManager::new(root.clone())
        .session("alice", std::slice::from_ref(&notes))
        .unwrap();
    {
        let mut app = first.lock().await;
        app.select("notes".to_string()).unwrap();
        app.cd(Some("docs".to_string())).await.unwrap();
        app.save().unwrap();
    }
    assert!(!root.join("bob/session.toml").exists());

    let again = SessionManager::new(root)
        .session("alice", &[notes])
        .unwrap();
    let mut app = again.lock().await;
    app.restore_session().await.unwrap();
    assert_eq!(app.current_vault().as_deref(), Some("notes"));
    assert_eq!(app.pwd(), "/docs");
}

#[cfg(unix)]
#[test]
fn per_identity_directories_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let manager = SessionManager::new(dir.path().join("users"));
    let alice = manager.session("alice", &[]).unwrap();
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&dir.path().join("users/alice")), 0o700);
    assert_eq!(mode(alice.local_root()), 0o700);
}

#[cfg(unix)]
#[test]
fn an_existing_session_directory_is_made_private_and_a_symlink_is_refused() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;

    let users = dir.path().join("users");
    let alice = users.join("alice");
    let local = alice.join("local");
    std::fs::create_dir_all(&local).unwrap();
    std::fs::set_permissions(&alice, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&local, std::fs::Permissions::from_mode(0o777)).unwrap();
    let session = SessionManager::new(users).session("alice", &[]).unwrap();
    assert_eq!(mode(&alice), 0o700);
    assert_eq!(mode(session.local_root()), 0o700);

    let target = dir.path().join("target");
    std::fs::create_dir(&target).unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
    let users = dir.path().join("users-symlink");
    std::fs::create_dir(&users).unwrap();
    std::os::unix::fs::symlink(&target, users.join("bob")).unwrap();
    let error = SessionManager::new(users)
        .session("bob", &[])
        .unwrap_err()
        .to_string();
    assert!(error.contains("session directory"), "{error}");
    assert_eq!(mode(&target), 0o755);
}

#[tokio::test]
async fn two_writes_on_one_handle_are_serialised_by_the_write_gate() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), b"v0").unwrap();
    let session_dir = tempfile::tempdir().unwrap();
    let (slow, started, release) = slow_vault("slow", dir.path());
    let app = App::with_vaults(session_dir.path().join("session.toml"), vec![slow]).unwrap();
    let handle = app.handle();
    let vault = handle.bind("slow").unwrap();
    let id = ObjectId::from("a.txt");

    let first = {
        let handle = handle.clone();
        let vault = vault.clone();
        let id = id.clone();
        tokio::spawn(async move {
            handle
                .write_object_bytes_in(&vault, id, b"first".to_vec())
                .await
        })
    };
    started.notified().await;
    let mut second = tokio::spawn({
        let handle = handle.clone();
        let vault = vault.clone();
        let id = id.clone();
        async move {
            handle
                .write_object_bytes_in(&vault, id, b"second".to_vec())
                .await
        }
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut second)
            .await
            .is_err(),
        "the second write must wait behind the first"
    );

    release.notify_one();
    tokio::time::timeout(Duration::from_secs(2), first)
        .await
        .expect("the first write should finish")
        .unwrap()
        .unwrap();
    started.notified().await;
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(2), second)
        .await
        .expect("the second write should finish")
        .unwrap()
        .unwrap();
    assert_eq!(std::fs::read(dir.path().join("a.txt")).unwrap(), b"second");
}
