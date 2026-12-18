use super::*;
use crate::vault_creation::KeyBackup;

fn draft(name: &str, storage: VaultStorage) -> VaultDraft {
    VaultDraft {
        name: name.to_owned(),
        root_id: String::new(),
        storage,
        backup: None,
    }
}

fn create(
    app: &mut App,
    draft: VaultDraft,
    files: &mut SavedVaultFiles,
    dir: &Path,
) -> Result<String> {
    app.create_vault_at(
        draft,
        files,
        &dir.join("configs"),
        Some(&dir.join("managed")),
        |name| dir.join("keys").join(format!("{name}.key")),
    )
    .map(|outcome| outcome.name)
}

fn test_app(dir: &Path) -> App {
    App {
        state_path: dir.join("session.toml"),
        ..App::default()
    }
}

#[test]
fn duplicate_names_do_not_write_new_vault_files_or_replace_a_registration() {
    let dir = tempfile::tempdir().unwrap();
    let mut first = test_app(dir.path());
    let mut stale = test_app(dir.path());
    let existing = dir.path().join("existing");
    std::fs::create_dir(&existing).unwrap();
    std::fs::write(existing.join("notes.txt"), "keep").unwrap();
    create(
        &mut first,
        draft("notes", VaultStorage::Existing(existing.clone())),
        &mut SavedVaultFiles::default(),
        dir.path(),
    )
    .unwrap();
    let mut files = SavedVaultFiles::default();
    assert!(
        create(
            &mut stale,
            draft("notes", VaultStorage::Managed),
            &mut files,
            dir.path()
        )
        .is_err()
    );
    assert_eq!(files.paths().count(), 0);
    assert!(!dir.path().join("managed").exists());
    assert_eq!(
        std::fs::read_to_string(existing.join("notes.txt")).unwrap(),
        "keep"
    );
    assert_eq!(first.vault_names(), ["notes"]);
    let cfg = dir.path().join("configs/notes.toml");
    first.forget_vault("notes".into()).unwrap();
    assert!(cfg.is_file());
    assert_eq!(std::fs::read_dir(existing).unwrap().count(), 1);
}

#[test]
fn encrypted_creation_writes_nothing_until_key_backup_is_confirmed() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    let mut files = SavedVaultFiles::default();
    let mut backup = KeyBackup::generate().unwrap();
    let recovered = backup.key().clone();
    let mut encrypted = draft("secret", VaultStorage::Managed);
    encrypted.backup = Some(backup);
    assert!(
        create(&mut app, encrypted, &mut files, dir.path())
            .unwrap_err()
            .to_string()
            .contains("backup")
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

    backup = KeyBackup::generate().unwrap();
    let expected = backup.key().to_text();
    assert_ne!(expected.as_str(), recovered.to_text().as_str());
    backup.confirm();
    let mut encrypted = draft("secret", VaultStorage::Managed);
    encrypted.backup = Some(backup);
    create(&mut app, encrypted, &mut files, dir.path()).unwrap();
    assert_eq!(files.paths().count(), 3);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("keys/secret.key"))
            .unwrap()
            .trim(),
        expected.as_str()
    );
}

#[test]
fn registration_failure_keeps_the_written_config_and_allows_retry() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    std::fs::create_dir(&app.state_path).unwrap();
    let mut files = SavedVaultFiles::default();
    assert!(
        create(
            &mut app,
            draft("notes", VaultStorage::Managed),
            &mut files,
            dir.path()
        )
        .is_err()
    );
    assert!(app.vault_names().is_empty());
    assert_eq!(files.paths().count(), 2);
    std::fs::remove_dir(&app.state_path).unwrap();
    create(
        &mut app,
        draft("notes", VaultStorage::Managed),
        &mut files,
        dir.path(),
    )
    .unwrap();
    assert_eq!(app.vault_names(), ["notes"]);
}

#[test]
fn invalid_vault_names_are_rejected_before_any_storage_is_created() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    for name in ["", "..", "../elsewhere", "back\\slash", "NUL.txt", "name."] {
        let mut files = SavedVaultFiles::default();
        assert!(
            create(
                &mut app,
                draft(name, VaultStorage::Managed),
                &mut files,
                dir.path()
            )
            .is_err()
        );
        assert_eq!(files.paths().count(), 0);
    }
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn registering_a_name_changed_by_another_session_preserves_the_open_vault() {
    let dir = tempfile::tempdir().unwrap();
    let make_config = |file: &str, name: &str| {
        let root = dir.path().join(file);
        std::fs::create_dir(&root).unwrap();
        let path = root.join("vault.toml");
        VaultConfig::new(name.into(), ObjectId::default(), OriginConfig::Fs { root })
            .save_new(&path)
            .unwrap();
        path
    };
    let first = make_config("one", "work");
    let second = make_config("two", "work");
    let mut app = test_app(dir.path());
    let mut other = test_app(dir.path());
    app.register_vault(first.clone()).unwrap();
    other.register_vault(first.clone()).unwrap();
    other.forget_vault("work".into()).unwrap();
    other.register_vault(second.clone()).unwrap();
    assert!(app.new_vault(second).is_err());
    assert_eq!(app.vault_configs["work"], first.canonicalize().unwrap());

    let reserved = make_config("reserved", "LOCAL");
    assert!(
        app.register_vault(reserved)
            .unwrap_err()
            .to_string()
            .contains("reserved")
    );
}

#[test]
fn an_invalid_advanced_origin_removes_its_files_and_allows_a_fixed_retry() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    let mut files = SavedVaultFiles::default();
    let mut backup = KeyBackup::generate().unwrap();
    backup.confirm();
    let mut invalid = draft(
        "nested",
        VaultStorage::Advanced(Box::new(OriginConfig::Vault {
            path: dir.path().join("missing.toml"),
        })),
    );
    invalid.backup = Some(backup);
    assert!(create(&mut app, invalid, &mut files, dir.path()).is_err());
    assert_eq!(files.paths().count(), 0);
    assert!(!dir.path().join("configs/nested.toml").exists());
    assert!(!dir.path().join("keys/nested.key").exists());
    assert!(app.vault_names().is_empty());

    let root = dir.path().join("inner");
    std::fs::create_dir(&root).unwrap();
    create(
        &mut app,
        draft("nested", VaultStorage::Existing(root)),
        &mut files,
        dir.path(),
    )
    .unwrap();
    assert_eq!(app.vault_names(), ["nested"]);
}

#[cfg(unix)]
#[test]
fn a_failed_key_write_removes_managed_storage_and_lets_a_different_name_start() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    std::fs::create_dir(dir.path().join("keys")).unwrap();
    std::fs::write(dir.path().join("keys/notes.key"), "existing key").unwrap();
    let mut backup = KeyBackup::generate().unwrap();
    backup.confirm();
    let mut encrypted = draft("notes", VaultStorage::Managed);
    encrypted.backup = Some(backup);
    let mut files = SavedVaultFiles::default();

    let error = create(&mut app, encrypted, &mut files, dir.path())
        .unwrap_err()
        .to_string();
    assert!(error.contains("Couldn't save the key"), "{error}");
    assert_eq!(files.paths().count(), 0);
    assert!(!dir.path().join("managed/notes").exists());
    assert_eq!(
        std::fs::read_to_string(dir.path().join("keys/notes.key")).unwrap(),
        "existing key"
    );

    create(
        &mut app,
        draft("other", VaultStorage::Managed),
        &mut files,
        dir.path(),
    )
    .unwrap();
    assert_eq!(app.vault_names(), ["other"]);
}

#[cfg(unix)]
#[test]
fn a_failed_config_save_keeps_the_written_key_and_reuses_it_on_retry() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    // A dangling symlink makes the config path look absent to `symlink_metadata`, then makes
    // `save_new` fail while creating its parent.
    std::os::unix::fs::symlink(
        dir.path().join("missing-config-dir"),
        dir.path().join("configs"),
    )
    .unwrap();
    let mut backup = KeyBackup::generate().unwrap();
    let expected = backup.key().to_text().as_str().to_owned();
    backup.confirm();
    let retry_backup = backup.clone();
    let mut encrypted = draft("notes", VaultStorage::Managed);
    encrypted.backup = Some(backup);
    let mut files = SavedVaultFiles::default();

    let error = create(&mut app, encrypted, &mut files, dir.path())
        .unwrap_err()
        .to_string();
    assert!(error.contains("Couldn't save the config"), "{error}");
    assert!(error.contains("key was saved at"), "{error}");
    assert_eq!(files.paths().count(), 1);
    assert!(!files.has_saved_config());
    assert_eq!(
        std::fs::read_to_string(dir.path().join("keys/notes.key"))
            .unwrap()
            .trim(),
        expected
    );
    assert!(!dir.path().join("managed/notes").exists());

    std::fs::remove_file(dir.path().join("configs")).unwrap();
    std::fs::create_dir(dir.path().join("configs")).unwrap();
    let mut retry = draft("notes", VaultStorage::Managed);
    retry.backup = Some(retry_backup);
    create(&mut app, retry, &mut files, dir.path()).unwrap();
    assert_eq!(app.vault_names(), ["notes"]);
    assert!(files.has_saved_config());
    assert_eq!(
        std::fs::read_to_string(dir.path().join("keys/notes.key"))
            .unwrap()
            .trim(),
        expected
    );
}

#[cfg(unix)]
#[test]
fn a_failed_config_save_allows_a_different_name_and_keeps_the_key_file() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    std::os::unix::fs::symlink(
        dir.path().join("missing-config-dir"),
        dir.path().join("configs"),
    )
    .unwrap();
    let mut backup = KeyBackup::generate().unwrap();
    let expected = backup.key().to_text().as_str().to_owned();
    backup.confirm();
    let mut encrypted = draft("notes", VaultStorage::Managed);
    encrypted.backup = Some(backup);
    let mut files = SavedVaultFiles::default();
    assert!(create(&mut app, encrypted, &mut files, dir.path()).is_err());
    assert_eq!(
        std::fs::read_to_string(dir.path().join("keys/notes.key"))
            .unwrap()
            .trim(),
        expected
    );

    std::fs::remove_file(dir.path().join("configs")).unwrap();
    std::fs::create_dir(dir.path().join("configs")).unwrap();
    create(
        &mut app,
        draft("other", VaultStorage::Managed),
        &mut files,
        dir.path(),
    )
    .unwrap();
    assert_eq!(app.vault_names(), ["other"]);
    assert!(dir.path().join("keys/notes.key").is_file());
    assert!(dir.path().join("managed/other").is_dir());
    assert!(
        files.paths().all(|path| !path.ends_with("notes.key")),
        "the new draft no longer owns the old key"
    );
}

#[cfg(unix)]
#[test]
fn a_reused_matching_key_is_not_deleted_when_the_new_config_cannot_open() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    let mut backup = KeyBackup::generate().unwrap();
    let expected = backup.key().to_text().as_str().to_owned();
    backup.confirm();
    std::fs::create_dir_all(dir.path().join("keys")).unwrap();
    std::fs::write(dir.path().join("keys/notes.key"), format!("{expected}\n")).unwrap();

    let mut invalid = draft(
        "notes",
        VaultStorage::Advanced(Box::new(OriginConfig::Vault {
            path: dir.path().join("missing.toml"),
        })),
    );
    invalid.backup = Some(backup);
    let mut files = SavedVaultFiles::default();
    assert!(create(&mut app, invalid, &mut files, dir.path()).is_err());
    assert!(dir.path().join("keys/notes.key").is_file());
    assert_eq!(files.paths().count(), 0);
}

#[cfg(unix)]
#[test]
fn a_new_confirmed_backup_never_reuses_a_different_retained_key() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    std::os::unix::fs::symlink(
        dir.path().join("missing-config-dir"),
        dir.path().join("configs"),
    )
    .unwrap();
    let mut old_backup = KeyBackup::generate().unwrap();
    old_backup.confirm();
    let retry_old = old_backup.clone();
    let mut encrypted = draft("notes", VaultStorage::Managed);
    encrypted.backup = Some(old_backup);
    let mut files = SavedVaultFiles::default();
    assert!(create(&mut app, encrypted, &mut files, dir.path()).is_err());
    let old_key = std::fs::read_to_string(dir.path().join("keys/notes.key")).unwrap();

    std::fs::remove_file(dir.path().join("configs")).unwrap();
    std::fs::create_dir(dir.path().join("configs")).unwrap();
    let mut new_backup = KeyBackup::generate().unwrap();
    new_backup.confirm();
    let mut changed = draft("notes", VaultStorage::Managed);
    changed.backup = Some(new_backup);
    let error = create(&mut app, changed, &mut files, dir.path())
        .unwrap_err()
        .to_string();
    assert!(error.contains("different key file"), "{error}");
    assert!(!dir.path().join("configs/notes.toml").exists());
    assert!(!dir.path().join("managed/notes").exists());
    assert_eq!(
        std::fs::read_to_string(dir.path().join("keys/notes.key")).unwrap(),
        old_key
    );
    assert!(app.vault_names().is_empty());

    let mut retry = draft("notes", VaultStorage::Managed);
    retry.backup = Some(retry_old);
    create(&mut app, retry, &mut files, dir.path()).unwrap();
    assert_eq!(app.vault_names(), ["notes"]);
}

#[cfg(unix)]
#[test]
fn a_matching_existing_key_is_reused_without_rewriting_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    let mut backup = KeyBackup::generate().unwrap();
    let expected = backup.key().to_text().as_str().to_owned();
    backup.confirm();
    std::fs::create_dir_all(dir.path().join("keys")).unwrap();
    std::fs::write(dir.path().join("keys/notes.key"), format!("{expected}\n")).unwrap();
    let mut encrypted = draft("notes", VaultStorage::Managed);
    encrypted.backup = Some(backup);
    let mut files = SavedVaultFiles::default();
    create(&mut app, encrypted, &mut files, dir.path()).unwrap();
    assert_eq!(app.vault_names(), ["notes"]);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("keys/notes.key"))
            .unwrap()
            .trim(),
        expected
    );
}

#[cfg(unix)]
#[test]
fn a_failed_alternative_keeps_the_original_retained_key_for_retry() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    std::os::unix::fs::symlink(
        dir.path().join("missing-config-dir"),
        dir.path().join("configs"),
    )
    .unwrap();
    let mut backup = KeyBackup::generate().unwrap();
    let expected = backup.key().to_text().as_str().to_owned();
    backup.confirm();
    let retry_backup = backup.clone();
    let mut encrypted = draft("notes", VaultStorage::Managed);
    encrypted.backup = Some(backup.clone());
    let mut files = SavedVaultFiles::default();
    assert!(create(&mut app, encrypted, &mut files, dir.path()).is_err());
    assert_eq!(files.paths().count(), 1);

    // Storage validation fails after switching to another name: previous bookkeeping stays.
    let mut failed_alternative = draft(
        "other",
        VaultStorage::Existing(dir.path().join("does-not-exist")),
    );
    failed_alternative.backup = Some(backup.clone());
    assert!(create(&mut app, failed_alternative, &mut files, dir.path()).is_err());
    assert_eq!(files.paths().count(), 1);
    assert!(files.paths().any(|path| path.ends_with("notes.key")));

    std::fs::remove_file(dir.path().join("configs")).unwrap();
    std::fs::create_dir(dir.path().join("configs")).unwrap();

    // Name validation also fails without dropping the retained key.
    std::fs::write(dir.path().join("configs/taken.toml"), "taken").unwrap();
    let mut duplicate = draft("taken", VaultStorage::Managed);
    duplicate.backup = Some(backup);
    assert!(create(&mut app, duplicate, &mut files, dir.path()).is_err());
    assert!(files.paths().any(|path| path.ends_with("notes.key")));

    let mut retry = draft("notes", VaultStorage::Managed);
    retry.backup = Some(retry_backup);
    create(&mut app, retry, &mut files, dir.path()).unwrap();
    assert_eq!(app.vault_names(), ["notes"]);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("keys/notes.key"))
            .unwrap()
            .trim(),
        expected
    );
}

#[cfg(unix)]
#[test]
fn an_unencrypted_attempt_drops_stale_key_bookkeeping_but_keeps_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    std::os::unix::fs::symlink(
        dir.path().join("missing-config-dir"),
        dir.path().join("configs"),
    )
    .unwrap();
    let mut backup = KeyBackup::generate().unwrap();
    backup.confirm();
    let mut encrypted = draft("notes", VaultStorage::Managed);
    encrypted.backup = Some(backup);
    let mut files = SavedVaultFiles::default();
    assert!(create(&mut app, encrypted, &mut files, dir.path()).is_err());
    let key_path = dir.path().join("keys/notes.key");
    assert!(key_path.is_file());

    std::fs::remove_file(dir.path().join("configs")).unwrap();
    std::fs::create_dir(dir.path().join("configs")).unwrap();
    create(
        &mut app,
        draft("notes", VaultStorage::Managed),
        &mut files,
        dir.path(),
    )
    .unwrap();
    assert_eq!(app.vault_names(), ["notes"]);
    assert!(key_path.is_file());
    assert!(
        files.paths().all(|path| !path.ends_with("notes.key")),
        "unencrypted config bookkeeping must not keep the old key"
    );
}

#[cfg(unix)]
#[test]
fn an_unremovable_storage_folder_keeps_its_record_for_a_cleanup_retry() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    std::fs::create_dir(dir.path().join("keys")).unwrap();
    std::fs::write(dir.path().join("keys/notes.key"), "different key").unwrap();
    let storage = dir.path().join("managed/notes");
    let mut backup = KeyBackup::generate().unwrap();
    backup.confirm();
    let mut encrypted = draft("notes", VaultStorage::Managed);
    encrypted.backup = Some(backup);
    let mut files = SavedVaultFiles::default();
    let key_path = dir.path().join("keys/notes.key");
    let error = app
        .create_vault_at(
            encrypted,
            &mut files,
            &dir.path().join("configs"),
            Some(&dir.path().join("managed")),
            |_| {
                std::fs::write(storage.join("keep.txt"), b"not ours").unwrap();
                key_path.clone()
            },
        )
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("Couldn't remove"),
        "{error:#}"
    );
    assert_eq!(files.storage, Some(storage.clone()));
    assert!(storage.join("keep.txt").is_file());

    std::fs::remove_file(storage.join("keep.txt")).unwrap();
    let mut backup = KeyBackup::generate().unwrap();
    backup.confirm();
    let mut retry = draft("notes", VaultStorage::Managed);
    retry.backup = Some(backup);
    let error = app
        .create_vault_at(
            retry,
            &mut files,
            &dir.path().join("configs"),
            Some(&dir.path().join("managed")),
            |_| key_path.clone(),
        )
        .unwrap_err();
    assert!(
        error.to_string().contains("Couldn't save the key"),
        "{error}"
    );
    assert_eq!(files.storage, None);
    assert!(!storage.exists());
}

#[test]
fn discarding_a_failed_creation_removes_managed_storage_key_and_config() {
    let dir = tempfile::tempdir().unwrap();
    let storage = dir.path().join("managed/notes");
    std::fs::create_dir_all(&storage).unwrap();
    let key = dir.path().join("keys/notes.key");
    std::fs::create_dir_all(key.parent().unwrap()).unwrap();
    std::fs::write(&key, b"key").unwrap();
    let config = dir.path().join("configs/notes.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, b"config").unwrap();
    let mut files = SavedVaultFiles {
        target: Some(config.clone()),
        storage: Some(storage.clone()),
        key: Some(key.clone()),
        key_written: true,
        config: Some(config.clone()),
    };

    discard_created_files(&mut files).unwrap();

    assert_eq!(files.paths().count(), 0);
    assert!(!storage.exists());
    assert!(!key.exists());
    assert!(!config.exists());
}
