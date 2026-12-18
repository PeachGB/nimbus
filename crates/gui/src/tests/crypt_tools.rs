use super::*;
use nimbus_vault::crypt::encrypt_bytes;

#[test]
fn a_new_key_file_loads_and_is_never_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vault.key");
    let key = CryptKey::generate().unwrap();

    write_new_key(&path, &key).unwrap();
    assert!(CryptKey::load(Some(&path), None).is_ok());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    let before = std::fs::read(&path).unwrap();
    let error = write_new_key(&path, &key).unwrap_err().to_string();
    assert!(error.contains("already exists"), "{error}");
    assert!(error.contains("never replaces a key file"), "{error}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn the_loss_warning_says_what_losing_the_key_means() {
    assert!(KEY_LOSS_WARNING.contains("losing the key loses the data"));
    assert!(KEY_LOSS_WARNING.contains("Back it up"));
}

#[tokio::test]
async fn decrypt_recovers_a_file_and_refuses_to_overwrite_without_replace() {
    let dir = tempfile::tempdir().unwrap();
    let key_path = dir.path().join("vault.key");
    let key = CryptKey::generate().unwrap();
    write_new_key(&key_path, &key).unwrap();
    let input = dir.path().join("notes.txt");
    std::fs::write(&input, encrypt_bytes(&key, b"recovered").unwrap()).unwrap();
    let output = dir.path().join("notes.plain.txt");

    let request = |replace| DecryptRequest {
        input: input.clone(),
        output: output.clone(),
        key_file: Some(key_path.clone()),
        key_env: None,
        replace,
    };

    assert_eq!(decrypt(request(false)).await.unwrap(), 9);
    assert_eq!(std::fs::read(&output).unwrap(), b"recovered");

    let error = decrypt(request(false)).await.unwrap_err().to_string();
    assert!(error.contains("already exists"), "{error}");
    assert!(error.contains("Replace"), "{error}");
    assert_eq!(std::fs::read(&output).unwrap(), b"recovered");

    // Replace overwrites it and succeeds.
    std::fs::write(&output, b"old").unwrap();
    decrypt(request(true)).await.unwrap();
    assert_eq!(std::fs::read(&output).unwrap(), b"recovered");
}

#[tokio::test]
async fn decrypt_with_the_wrong_key_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let right = dir.path().join("right.key");
    let wrong = dir.path().join("wrong.key");
    let right_key = CryptKey::generate().unwrap();
    write_new_key(&right, &right_key).unwrap();
    write_new_key(&wrong, &CryptKey::generate().unwrap()).unwrap();
    let input = dir.path().join("in");
    std::fs::write(&input, encrypt_bytes(&right_key, b"x").unwrap()).unwrap();
    let output = dir.path().join("out");

    let error = decrypt(DecryptRequest {
        input: input.clone(),
        output: output.clone(),
        key_file: Some(wrong),
        key_env: None,
        replace: false,
    })
    .await
    .unwrap_err()
    .to_string();
    assert!(error.contains("different key"), "{error}");
    assert!(!output.exists());
}

#[tokio::test]
async fn decrypt_names_the_input_file_when_the_object_is_damaged() {
    let dir = tempfile::tempdir().unwrap();
    let key_path = dir.path().join("vault.key");
    let key = CryptKey::generate().unwrap();
    write_new_key(&key_path, &key).unwrap();
    let input = dir.path().join("damaged");
    std::fs::write(&input, b"not a ciphertext").unwrap();
    let output = dir.path().join("out");

    let error = decrypt(DecryptRequest {
        input: input.clone(),
        output,
        key_file: Some(key_path),
        key_env: None,
        replace: false,
    })
    .await
    .unwrap_err()
    .to_string();
    assert!(error.starts_with("decrypting "), "{error}");
    assert!(error.contains("damaged"), "{error}");
}

#[tokio::test]
async fn decrypt_requires_exactly_one_key_source() {
    let dir = tempfile::tempdir().unwrap();
    let request = |key_file, key_env| DecryptRequest {
        input: dir.path().join("in"),
        output: dir.path().join("out"),
        key_file,
        key_env,
        replace: false,
    };

    let neither = decrypt(request(None, None)).await.unwrap_err().to_string();
    assert!(
        neither.contains("set one of key_file or key_env"),
        "{neither}"
    );

    let both = decrypt(request(
        Some(dir.path().join("a.key")),
        Some("NIMBUS_TEST_KEY".into()),
    ))
    .await
    .unwrap_err()
    .to_string();
    assert!(
        both.contains("set only one of key_file or key_env"),
        "{both}"
    );
}
