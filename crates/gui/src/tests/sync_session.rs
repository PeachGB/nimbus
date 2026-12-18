use crate::support::sync_session;

#[tokio::test]
async fn push_copies_the_local_vault_into_the_peer_and_reports_it() {
    let dir = tempfile::tempdir().unwrap();
    let session = sync_session(dir.path());
    std::fs::write(dir.path().join("LOCAL/a.txt"), b"local-data").unwrap();

    let bindings = session.bind_sync("backup").unwrap();
    let outcome = session
        .push(bindings.peer, bindings.local, false)
        .await
        .unwrap();

    assert_eq!(outcome.report.copied.len(), 1);
    assert_eq!(
        std::fs::read(dir.path().join("backup/a.txt")).unwrap(),
        b"local-data"
    );
}

#[tokio::test]
async fn pull_copies_the_peer_into_the_local_vault() {
    let dir = tempfile::tempdir().unwrap();
    let session = sync_session(dir.path());
    std::fs::write(dir.path().join("backup/a.txt"), b"remote-data").unwrap();

    let bindings = session.bind_sync("backup").unwrap();
    let outcome = session
        .pull(bindings.peer, bindings.local, false)
        .await
        .unwrap();

    assert_eq!(outcome.report.copied.len(), 1);
    assert_eq!(
        std::fs::read(dir.path().join("LOCAL/a.txt")).unwrap(),
        b"remote-data"
    );
}

#[tokio::test]
async fn syncing_an_unknown_vault_fails_in_plain_language() {
    let dir = tempfile::tempdir().unwrap();
    let session = sync_session(dir.path());

    let error = session.bind_sync("missing").unwrap_err();

    assert!(
        error.to_string().to_lowercase().contains("missing"),
        "{error:#}"
    );
}

#[tokio::test]
async fn push_is_refused_when_the_peer_was_replaced_after_it_started() {
    let dir = tempfile::tempdir().unwrap();
    let session = sync_session(dir.path());
    std::fs::write(dir.path().join("LOCAL/a.txt"), b"local-data").unwrap();
    std::fs::write(dir.path().join("backup/a.txt"), b"old-peer-data").unwrap();
    let bindings = session.bind_sync("backup").unwrap();

    let replacement = crate::support::replace_vault(&session, dir.path(), "backup").await;
    let failure = session
        .push(bindings.peer, bindings.local, false)
        .await
        .unwrap_err();

    assert!(failure.stale, "{failure:?}");
    assert_eq!(
        failure.summary,
        "Didn't change anything: “backup” was removed or replaced."
    );
    assert_eq!(
        std::fs::read(dir.path().join("LOCAL/a.txt")).unwrap(),
        b"local-data"
    );
    assert!(!replacement.join("a.txt").exists());
    assert_eq!(
        std::fs::read(dir.path().join("backup/a.txt")).unwrap(),
        b"old-peer-data"
    );
}

#[tokio::test]
async fn a_forced_push_is_refused_when_local_was_replaced_after_it_started() {
    let dir = tempfile::tempdir().unwrap();
    let session = sync_session(dir.path());
    std::fs::write(dir.path().join("LOCAL/a.txt"), b"local-data").unwrap();
    let bindings = session.bind_sync("backup").unwrap();

    // Re-registering LOCAL from the same config issues a fresh registration id.
    {
        let mut state = session.state.lock().await;
        state.app.new_vault(dir.path().join("LOCAL.toml")).unwrap();
    }
    std::fs::write(dir.path().join("LOCAL/new-local.txt"), b"new-local").unwrap();
    let failure = session
        .push(bindings.peer, bindings.local, true)
        .await
        .unwrap_err();

    assert!(failure.stale, "{failure:?}");
    assert_eq!(
        failure.summary,
        "Didn't change anything: “LOCAL” was removed or replaced."
    );
    assert!(!dir.path().join("backup/a.txt").exists());
    assert_eq!(
        std::fs::read(dir.path().join("LOCAL/a.txt")).unwrap(),
        b"local-data"
    );
    assert!(!dir.path().join("backup/new-local.txt").exists());
}

#[tokio::test]
async fn pull_is_refused_when_the_peer_was_replaced_after_it_started() {
    let dir = tempfile::tempdir().unwrap();
    let session = sync_session(dir.path());
    std::fs::write(dir.path().join("LOCAL/a.txt"), b"local-data").unwrap();
    std::fs::write(dir.path().join("backup/a.txt"), b"old-peer-data").unwrap();
    let bindings = session.bind_sync("backup").unwrap();

    let replacement = crate::support::replace_vault(&session, dir.path(), "backup").await;
    let failure = session
        .pull(bindings.peer, bindings.local, false)
        .await
        .unwrap_err();

    assert!(failure.stale, "{failure:?}");
    assert_eq!(
        failure.summary,
        "Didn't change anything: “backup” was removed or replaced."
    );
    assert_eq!(
        std::fs::read(dir.path().join("LOCAL/a.txt")).unwrap(),
        b"local-data"
    );
    assert!(!replacement.join("a.txt").exists());
    assert_eq!(
        std::fs::read(dir.path().join("backup/a.txt")).unwrap(),
        b"old-peer-data"
    );
}
