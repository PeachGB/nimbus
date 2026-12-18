//! Against `App::default()`: an empty session with no vaults, which touches no files. A
//! session over real vaults needs a registered config, and registering one writes the user's
//! session file, so those paths are exercised by running the app (see the README).

use super::*;
use crate::support::{SlowBlock, fs_vault, reload_vault_config, save_vault_config, slow_vault};
use crate::{
    browser::{EntryKind, Item, Location},
    transfer::{Dest, Kind, Next, Source},
};
use futures::channel::mpsc;

fn session() -> Session {
    Session::new(NimbusApp::default())
}

#[tokio::test]
async fn refresh_at_home_lists_the_vaults() {
    let report = session().refresh().await;
    assert_eq!(report.failure, None);
    assert_eq!(report.snapshot.location, Location::home());
    assert_eq!(report.snapshot.listing, Ok(Vec::new()));
}

#[tokio::test]
async fn going_to_a_missing_vault_fails_in_plain_words_and_stays_put() {
    let report = session().goto(Location::vault_root("nope")).await;
    let failure = report.failure.expect("there is no such vault");
    assert_eq!(failure.summary, "Couldn't open the vault “nope”.");
    assert!(failure.detail.is_some());
    assert_eq!(report.snapshot.location, Location::home());
}

#[tokio::test]
async fn going_home_always_works() {
    let report = session().goto(Location::home()).await;
    assert_eq!(report.failure, None);
    assert_eq!(report.snapshot.location, Location::home());
}

#[tokio::test]
async fn a_session_that_never_started_is_not_saved() {
    // `App::default()` points at the real session file: saving it would overwrite the user's.
    let closed = session()
        .close_out(Vec::new(), None, SAVE_WAIT, std::future::ready(()))
        .await;
    assert_eq!(closed.saved, Ok(()));
    assert!(closed.checks.is_empty());
}

#[tokio::test]
async fn saving_gives_up_while_a_call_holds_the_session() {
    // A goto stuck on a vault that never answers holds the lock; closing must not wait on it.
    let session = session();
    let _busy = session.state.lock().await;
    let failure = session
        .clone()
        .close_out(
            Vec::new(),
            None,
            Duration::from_millis(10),
            std::future::ready(()),
        )
        .await
        .saved
        .expect_err("the session is busy");
    assert!(
        failure.summary.contains("still busy"),
        "{}",
        failure.summary
    );
}

#[tokio::test]
async fn the_last_edit_check_on_close_gives_up_while_a_vault_is_busy_and_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let vault_root = dir.path().join("vault");
    std::fs::create_dir(&vault_root).unwrap();
    let copy = dir.path().join("notes.txt");
    std::fs::write(&copy, b"saved just before closing").unwrap();
    // As last seen: before that save.
    let mut file = crate::support::opened_at(1, &copy);
    // The vault's `get` never answers, so the last edit check is still busy when closing.
    let slow = slow_vault("fs-vault", &vault_root, SlowBlock::Get);
    let app = NimbusApp::with_vaults(dir.path().join("session.toml"), vec![slow.vault]).unwrap();
    let session = Session::new(app);
    file.item.binding = Some(session.app().bind("fs-vault").unwrap());
    let _busy = session.state.lock().await;

    let started = std::time::Instant::now();
    let closed = session
        .clone()
        .close_out(
            vec![file],
            None,
            Duration::from_millis(50),
            std::future::ready(()),
        )
        .await;
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "one deadline for both"
    );
    let [(_, Check::Failed { failure, .. })] = closed.checks.as_slice() else {
        panic!("{:?}", closed.checks);
    };
    assert!(
        failure.summary.contains("“notes.txt”"),
        "{}",
        failure.summary
    );
    assert!(
        failure.summary.contains("still busy"),
        "{}",
        failure.summary
    );
    assert!(closed.saved.is_err());
    assert_eq!(
        std::fs::read(&copy).unwrap(),
        b"saved just before closing",
        "the copy is left alone"
    );
}

#[tokio::test]
async fn navigating_and_listing_do_not_wait_behind_a_running_transfer_step() {
    let dir = tempfile::tempdir().unwrap();
    let fast_root = dir.path().join("fast");
    let slow_root = dir.path().join("slow");
    std::fs::create_dir(&fast_root).unwrap();
    std::fs::create_dir(&slow_root).unwrap();
    std::fs::write(fast_root.join("notes.txt"), b"hello").unwrap();
    let slow = slow_vault("slow", &slow_root, SlowBlock::Send);
    let app = NimbusApp::with_vaults(
        dir.path().join("session.toml"),
        vec![fs_vault("fast", &fast_root), slow.vault],
    )
    .unwrap();
    let session = Session::new(app);

    let item = Item {
        vault: "fast".to_string(),
        binding: Some(session.app().bind("fast").unwrap()),
        path: PathBuf::from("/notes.txt"),
        name: "notes.txt".to_string(),
        kind: EntryKind::File,
    };
    let dest = Location::vault_root("slow").with_binding(session.app().bind("slow").unwrap());
    let mut plan = session
        .clone()
        .plan(Kind::Copy, vec![Source::Vault(item)], Dest::Vault(dest))
        .await
        .unwrap();
    let Next::Done(steps) = plan.advance() else {
        panic!("copying into an empty folder shouldn't ask");
    };
    let (sender, _) = mpsc::unbounded();
    let transfer = tokio::spawn(
        session
            .clone()
            .run(steps[0].clone(), ProgressBatch::new(sender)),
    );

    // The transfer is in flight and blocked inside the slow vault's write.
    let _permit = slow.started.acquire().await.unwrap();

    // Navigating and listing a tab still completes promptly, and so does a refresh.
    let report = tokio::time::timeout(
        Duration::from_millis(500),
        session.clone().goto(Location::vault_root("fast")),
    )
    .await
    .expect("navigation must not wait behind the transfer");
    assert_eq!(report.failure, None);
    let entries = report.snapshot.listing.expect("listing succeeds");
    assert_eq!(
        entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
        ["notes.txt"]
    );
    let refreshed = tokio::time::timeout(Duration::from_millis(500), session.clone().refresh())
        .await
        .expect("refresh must not wait behind the transfer");
    assert_eq!(refreshed.failure, None);
    assert_eq!(refreshed.snapshot.location.vault.as_deref(), Some("fast"));
    assert_eq!(refreshed.snapshot.location.path, Path::new("/"));
    assert!(refreshed.snapshot.location.binding.is_some());

    // Navigating to the slow vault itself also works: only its in-flight write is blocked.
    let slow_report = tokio::time::timeout(
        Duration::from_millis(500),
        session.clone().goto(Location::vault_root("slow")),
    )
    .await
    .expect("navigation into the slow vault must not wait behind its transfer");
    assert_eq!(slow_report.failure, None);

    slow.release.notify_one();
    tokio::time::timeout(Duration::from_secs(2), transfer)
        .await
        .expect("the released transfer should finish")
        .unwrap()
        .expect("the copy succeeds");
    assert_eq!(
        std::fs::read(slow_root.join("notes.txt")).unwrap(),
        b"hello"
    );
}

#[tokio::test]
async fn closing_gives_up_while_a_transfer_is_still_writing() {
    let dir = tempfile::tempdir().unwrap();
    let source_root = dir.path().join("source");
    let slow_root = dir.path().join("slow");
    std::fs::create_dir(&source_root).unwrap();
    std::fs::create_dir(&slow_root).unwrap();
    std::fs::write(source_root.join("notes.txt"), b"hello").unwrap();
    let slow = slow_vault("slow", &slow_root, SlowBlock::Send);
    let app = NimbusApp::with_vaults(
        dir.path().join("session.toml"),
        vec![fs_vault("source", &source_root), slow.vault],
    )
    .unwrap();
    let session = Session::new(app);

    let item = Item {
        vault: "source".to_string(),
        binding: Some(session.app().bind("source").unwrap()),
        path: PathBuf::from("/notes.txt"),
        name: "notes.txt".to_string(),
        kind: EntryKind::File,
    };
    let dest = Location::vault_root("slow").with_binding(session.app().bind("slow").unwrap());
    let mut plan = session
        .clone()
        .plan(Kind::Copy, vec![Source::Vault(item)], Dest::Vault(dest))
        .await
        .unwrap();
    let Next::Done(steps) = plan.advance() else {
        panic!("copying into an empty folder shouldn't ask");
    };
    let (sender, _) = mpsc::unbounded();
    let transfer = tokio::spawn(
        session
            .clone()
            .run(steps[0].clone(), ProgressBatch::new(sender)),
    );
    let _permit = slow.started.acquire().await.unwrap();

    let started = std::time::Instant::now();
    let closed = session
        .clone()
        .close_out(
            Vec::new(),
            None,
            Duration::from_millis(50),
            std::future::ready(()),
        )
        .await;
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "closing must not wait past its deadline"
    );
    let failure = closed
        .saved
        .expect_err("the transfer still holds the write gate");
    assert!(
        failure.summary.contains("still busy"),
        "{}",
        failure.summary
    );
    assert!(
        !transfer.is_finished(),
        "the transfer must not be cancelled"
    );
    assert_ne!(
        std::fs::read(slow_root.join("notes.txt")).unwrap_or_default(),
        b"hello",
        "the blocked write must not have completed"
    );

    slow.release.notify_one();
    tokio::time::timeout(Duration::from_secs(2), transfer)
        .await
        .expect("the released transfer should finish")
        .unwrap()
        .expect("the copy succeeds");
    assert_eq!(
        std::fs::read(slow_root.join("notes.txt")).unwrap(),
        b"hello"
    );
}

#[tokio::test]
async fn close_out_gives_up_on_a_queue_that_never_settles_without_saving_the_session() {
    use nimbus_vault::object::{Metadata, Object, ObjectId};

    let dir = tempfile::tempdir().unwrap();
    let session = started_session(dir.path(), &["A"]).await;
    let vault_file = dir.path().join("A/notes.txt");
    std::fs::write(&vault_file, b"original").unwrap();
    let original = std::fs::metadata(&vault_file).unwrap();
    let local = dir.path().join("notes-copy.txt");
    std::fs::write(&local, b"changed just before closing").unwrap();
    let mut file = crate::support::opened_at(1, &local);
    file.item = Item {
        vault: "A".into(),
        binding: Some(session.app().bind("A").unwrap()),
        path: PathBuf::from("/notes.txt"),
        name: "notes.txt".into(),
        kind: EntryKind::File,
    };
    file.baseline = Object::Leaf {
        id: ObjectId::from("notes.txt"),
        name: "notes.txt".into(),
        meta: Metadata {
            size: Some(original.len()),
            modified: Some(original.modified().unwrap().into()),
            ..Metadata::new()
        },
    };
    // Move somewhere a save would persist, so writing the session file is observable.
    let moved = session.clone().goto(Location::vault_root("A")).await;
    assert_eq!(moved.failure, None);
    let session_file = dir.path().join("session.toml");
    let before = std::fs::read_to_string(&session_file).unwrap();
    assert!(!before.contains("current_vault = \"A\""), "{before}");
    // Keep the sender alive so the queue never settles during closing.
    let (_sender, receiver) = futures::channel::oneshot::channel::<()>();
    let started = std::time::Instant::now();
    let closed = session
        .clone()
        .close_out(vec![file], None, Duration::from_millis(500), async move {
            let _ = receiver.await;
        })
        .await;
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "closing must not wait past the queue's deadline"
    );
    let [(id, Check::Saved { .. })] = closed.checks.as_slice() else {
        panic!(
            "the edit check still runs while the queue is busy: {:?}",
            closed.checks
        );
    };
    assert_eq!(*id, 1);
    let failure = closed
        .saved
        .expect_err("the queue never settled, so the session was not saved");
    assert!(
        failure.summary.contains("still busy"),
        "{}",
        failure.summary
    );
    assert_eq!(
        std::fs::read(&vault_file).unwrap(),
        b"changed just before closing"
    );
    assert_eq!(
        std::fs::read_to_string(&session_file).unwrap(),
        before,
        "close must not write the session after the queue's deadline"
    );
}

#[test]
fn describe_names_folders_and_vaults() {
    assert_eq!(describe(&Location::home()), "the list of vaults");
    assert_eq!(describe(&Location::vault_root("v")), "the vault “v”");
    assert_eq!(
        describe(&Location::vault_root("v").child("docs")),
        "the folder “docs” in “v”"
    );
}

#[tokio::test]
async fn closing_reports_a_focused_location_that_cannot_be_restored() {
    let focus = Location::vault_root("missing");
    let mut state = State {
        app: NimbusApp::default(),
        started: false,
        position: None,
    };
    let failure = restore_focus_by(&mut state, &focus, Instant::now() + SAVE_WAIT)
        .await
        .expect_err("the missing vault must prevent saving");
    assert_eq!(
        failure.summary,
        "Couldn't remember the vault “missing” for next time."
    );
}

/// A started session saving to `dir/session.toml`, with each named vault registered from
/// `dir/<name>.toml` rooted at `dir/<name>`. `started` is set so closing actually saves, and
/// every save stays inside the test's temporary directory.
async fn started_session(dir: &Path, names: &[&str]) -> Session {
    let mut app = NimbusApp::with_session_file(dir.join("session.toml"));
    for name in names {
        let root = dir.join(name);
        let config = dir.join(format!("{name}.toml"));
        save_vault_config(&config, name, &root);
        app.register_vault(config).unwrap();
    }
    let session = Session::new(app);
    session.state.lock().await.started = true;
    session
}

async fn reload_same_config(session: &Session, dir: &Path, name: &str) -> PathBuf {
    let root = dir.join(format!("{name}-replacement"));
    reload_vault_config(&dir.join(format!("{name}.toml")), name, &root);
    let change = session
        .clone()
        .add_vault(dir.join(format!("{name}.toml")))
        .await;
    assert_eq!(change.result.as_deref(), Ok(name));
    assert_eq!(change.replaced.as_deref(), Some(name));
    root
}

#[tokio::test]
async fn closing_with_a_stale_focus_while_elsewhere_saves_the_vault_list() {
    let dir = tempfile::tempdir().unwrap();
    let session = started_session(dir.path(), &["A", "B"]).await;
    let old_binding = session.app().bind("A").unwrap();
    let old_focus = Location::vault_root("A").with_binding(old_binding);
    let moved = session.clone().goto(Location::vault_root("B")).await;
    assert_eq!(moved.failure, None);

    reload_same_config(&session, dir.path(), "A").await;
    let closed = session
        .clone()
        .close_out(
            Vec::new(),
            Some(old_focus),
            SAVE_WAIT,
            std::future::ready(()),
        )
        .await;
    assert_eq!(closed.saved, Ok(()));

    let state = session.state.lock().await;
    assert_eq!(state.app.current_vault(), None);
    assert_eq!(state.position, None);
    drop(state);
    let saved = std::fs::read_to_string(dir.path().join("session.toml")).unwrap();
    assert!(
        !saved.contains("current_vault = \"A\""),
        "close must not persist the replacement vault: {saved}"
    );
    assert_eq!(saved.matches("cwd_path").count(), 1, "{saved}");
    assert!(saved.contains("cwd_path = \"/\""), "{saved}");
}

#[tokio::test]
async fn closing_with_a_stale_focus_at_the_replacement_place_saves_the_vault_list() {
    let dir = tempfile::tempdir().unwrap();
    let session = started_session(dir.path(), &["A"]).await;
    let old_binding = session.app().bind("A").unwrap();
    let old_focus = Location::vault_root("A").with_binding(old_binding.clone());

    reload_same_config(&session, dir.path(), "A").await;
    let entered = session.clone().goto(Location::vault_root("A")).await;
    assert_eq!(entered.failure, None);
    assert_eq!(entered.snapshot.location.vault.as_deref(), Some("A"));
    assert_ne!(entered.snapshot.location.binding, Some(old_binding));

    let closed = session
        .clone()
        .close_out(
            Vec::new(),
            Some(old_focus),
            SAVE_WAIT,
            std::future::ready(()),
        )
        .await;
    assert_eq!(closed.saved, Ok(()));

    let state = session.state.lock().await;
    assert_eq!(state.app.current_vault(), None);
    assert_eq!(state.position, None);
    drop(state);
    let saved = std::fs::read_to_string(dir.path().join("session.toml")).unwrap();
    assert!(
        !saved.contains("current_vault = \"A\""),
        "same-place stale focus must still return to the vault list: {saved}"
    );
}

#[tokio::test]
async fn closing_with_a_current_focus_still_restores_its_folder() {
    let dir = tempfile::tempdir().unwrap();
    let session = started_session(dir.path(), &["A", "B"]).await;
    std::fs::create_dir_all(dir.path().join("A/docs")).unwrap();
    let binding = session.app().bind("A").unwrap();
    let focus = Location {
        vault: Some("A".into()),
        binding: Some(binding.clone()),
        path: PathBuf::from("/docs"),
    };
    let moved = session.clone().goto(Location::vault_root("B")).await;
    assert_eq!(moved.failure, None);

    let closed = session
        .clone()
        .close_out(Vec::new(), Some(focus), SAVE_WAIT, std::future::ready(()))
        .await;
    assert_eq!(closed.saved, Ok(()));

    let state = session.state.lock().await;
    assert_eq!(state.app.current_vault().as_deref(), Some("A"));
    assert_eq!(state.app.pwd(), "/docs");
    let position = state.position.as_ref().expect("the current focus is bound");
    assert_eq!(position.vault.as_deref(), Some("A"));
    assert_eq!(position.path, PathBuf::from("/docs"));
    assert_eq!(position.binding.as_ref(), Some(&binding));
    drop(state);
    let saved = std::fs::read_to_string(dir.path().join("session.toml")).unwrap();
    assert!(saved.contains("current_vault = \"A\""), "{saved}");
    assert!(saved.contains("cwd_path = \"/docs\""), "{saved}");
}

#[tokio::test]
async fn a_directory_argument_that_cannot_be_opened_keeps_the_restored_session() {
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::vault_session(dir.path(), &["fs-vault"]);
    std::fs::create_dir(dir.path().join("fs-vault/docs")).unwrap();
    let opened = session
        .clone()
        .goto(crate::support::at("fs-vault", "/docs"))
        .await;
    assert_eq!(opened.failure, None);
    let before = opened.snapshot.location.clone();

    let outside = tempfile::tempdir().unwrap();
    let report = session
        .open_local_directory(outside.path().to_path_buf())
        .await;
    let failure = report
        .failure
        .expect("there is no LOCAL vault in this session");
    assert!(
        failure.summary.starts_with("Couldn't open “"),
        "{}",
        failure.summary
    );
    let detail = failure.detail.unwrap_or_default();
    assert!(detail.contains("local vault"), "{detail}");
    assert_eq!(report.snapshot.location, before);
}

#[test]
fn pinning_a_copy_preserves_the_scratch_root_for_an_opener_that_is_still_running() {
    let session = session();
    let first = session.scratch_subdir(1).unwrap();
    let root = first.parent().unwrap().to_owned();
    session.release_scratch(true);
    let second = session.scratch_subdir(2).unwrap();
    assert_eq!(second.parent(), Some(root.as_path()));
    session.release_scratch(false);
    drop(session);
    assert!(first.is_dir());
    assert!(second.is_dir());
    std::fs::remove_dir_all(&root).unwrap();
}

#[tokio::test]
async fn a_focused_tab_moved_by_name_does_not_inherit_another_vaults_binding() {
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::vault_session(dir.path(), &["A", "B"]);
    let opened = session.clone().goto(Location::vault_root("A")).await;
    assert_eq!(opened.failure, None);
    let mut state = session.state.lock().await;
    let a_binding = state
        .position
        .as_ref()
        .and_then(|location| location.binding.clone())
        .expect("vault A is bound");

    let b_focus = Location::vault_root("B");
    restore_focus_by(&mut state, &b_focus, Instant::now() + SAVE_WAIT)
        .await
        .expect("moving the session to vault B");
    assert_eq!(state.app.current_vault().as_deref(), Some("B"));
    let position = state.position.as_ref().expect("position follows focus");
    assert_eq!(position.vault.as_deref(), Some("B"));
    assert_ne!(position.binding, Some(a_binding.clone()));
    assert_eq!(position.binding.as_ref(), state.app.bind("B").ok().as_ref());
    let current = state.current_location();
    assert_eq!(current.vault.as_deref(), Some("B"));
    assert_eq!(current.binding, position.binding);

    // A binding left from vault A must not be paired with vault B by current_location.
    state.position = Some(Location {
        vault: Some("A".to_string()),
        binding: Some(a_binding),
        path: PathBuf::from("/"),
    });
    state.app.select("B".to_string()).unwrap();
    state.app.cd(Some("/".to_string())).await.unwrap();
    let current = state.current_location();
    assert_eq!(current.vault.as_deref(), Some("B"));
    assert_eq!(current.binding, None, "must not reuse A's binding for B");
    let reported = report(&mut state, None).await;
    assert_eq!(reported.failure, None);
    assert_eq!(reported.snapshot.location.vault.as_deref(), Some("B"));
    assert_eq!(
        reported.snapshot.location.binding.as_ref(),
        state.app.bind("B").ok().as_ref()
    );
}

#[tokio::test]
async fn refreshing_a_listing_after_its_vault_is_replaced_returns_home_with_a_stale_notice() {
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::vault_session(dir.path(), &["A"]);
    std::fs::write(dir.path().join("A/old.txt"), b"original").unwrap();
    let opened = session.clone().goto(Location::vault_root("A")).await;
    assert_eq!(opened.failure, None);
    assert!(opened.snapshot.location.binding.is_some());

    let replacement = crate::support::replace_vault(&session, dir.path(), "A").await;
    std::fs::write(replacement.join("new.txt"), b"replacement").unwrap();

    let refreshed = session.clone().refresh().await;
    let failure = refreshed.failure.expect("a stale listing is refused");
    assert!(failure.stale, "{failure:?}");
    assert_eq!(
        failure.summary,
        "This folder couldn't be loaded: “A” was removed or replaced."
    );
    assert_eq!(refreshed.snapshot.location, Location::home());
    let entries = refreshed.snapshot.listing.unwrap();
    assert!(
        entries.iter().all(|entry| entry.name != "new.txt"),
        "the replacement's files must not be listed under the old tab"
    );
    assert!(entries.iter().any(|entry| entry.name == "A"));
    assert_eq!(
        std::fs::read(replacement.join("new.txt")).unwrap(),
        b"replacement"
    );
}

#[tokio::test]
async fn navigating_to_a_replaced_location_refuses_it_and_returns_home() {
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::vault_session(dir.path(), &["A"]);
    std::fs::write(dir.path().join("A/old.txt"), b"original").unwrap();
    let old = session
        .clone()
        .goto(Location::vault_root("A"))
        .await
        .snapshot
        .location;
    let replacement = crate::support::replace_vault(&session, dir.path(), "A").await;
    std::fs::write(replacement.join("new.txt"), b"replacement").unwrap();

    let refused = session.clone().goto(old).await;
    let failure = refused.failure.expect("stale navigation is refused");
    assert!(failure.stale, "{failure:?}");
    assert_eq!(refused.snapshot.location, Location::home());
    assert!(
        refused
            .snapshot
            .listing
            .unwrap()
            .iter()
            .all(|entry| entry.name != "new.txt")
    );

    // A fresh navigation names the vault again, so it binds the replacement.
    let fresh = session.clone().goto(Location::vault_root("A")).await;
    assert_eq!(fresh.failure, None);
    assert_eq!(fresh.snapshot.location.vault.as_deref(), Some("A"));
    assert!(
        fresh
            .snapshot
            .listing
            .unwrap()
            .iter()
            .any(|entry| entry.name == "new.txt")
    );
}
