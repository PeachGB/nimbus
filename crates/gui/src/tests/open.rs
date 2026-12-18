use super::*;
use crate::browser::EntryKind;
use crate::support::{item, vault_session};

const NAME: &str = "café notes.txt";

fn vault_file(dir: &Path) -> (Session, PathBuf) {
    let session = vault_session(dir, &["fs-vault"]);
    let docs = dir.join("fs-vault/docs");
    std::fs::create_dir(&docs).unwrap();
    let path = docs.join(NAME);
    std::fs::write(&path, b"original").unwrap();
    (session, path)
}

fn bound_item(session: &Session, name: &str, kind: EntryKind) -> Item {
    let mut item = item(name, kind);
    item.binding = Some(session.app().bind("fs-vault").unwrap());
    item
}

#[tokio::test]
async fn the_chosen_app_gets_a_private_copy_and_its_edits_return_to_the_source() {
    let dir = tempfile::tempdir().unwrap();
    let (session, source) = vault_file(dir.path());
    let file = session
        .clone()
        .open_with_launcher(
            1,
            bound_item(&session, NAME, EntryKind::File),
            async |path| {
                assert_ne!(path, source);
                assert_eq!(path.file_name().unwrap(), NAME);
                assert_eq!(std::fs::read(&path).unwrap(), b"original");
                std::fs::write(&path, b"saved by the other app").unwrap();
                Ok(Launch::Opened)
            },
        )
        .await
        .unwrap()
        .unwrap();

    assert!(matches!(
        session.check_edit(file).await,
        Check::Saved { .. }
    ));
    assert_eq!(std::fs::read(&source).unwrap(), b"saved by the other app");
}

#[tokio::test]
async fn dismissing_the_chooser_removes_only_its_own_working_copy() {
    let dir = tempfile::tempdir().unwrap();
    let (session, source) = vault_file(dir.path());
    let other_open = session.scratch_subdir(1).unwrap().join(NAME);
    std::fs::write(&other_open, b"another editor is using this").unwrap();
    let chooser_dir = session.scratch_subdir(2).unwrap();

    let opened = session
        .clone()
        .open_with_launcher(2, bound_item(&session, NAME, EntryKind::File), async |_| {
            Ok(Launch::Cancelled)
        })
        .await
        .unwrap();

    assert!(opened.is_none());
    assert!(!chooser_dir.exists());
    assert!(other_open.exists());
    assert_eq!(std::fs::read(source).unwrap(), b"original");
}

#[tokio::test]
async fn a_chooser_failure_reports_a_recoverable_copy() {
    let dir = tempfile::tempdir().unwrap();
    let (session, _) = vault_file(dir.path());
    let copy = session.scratch_subdir(1).unwrap().join(NAME);
    let failure = session
        .clone()
        .open_with_launcher(1, bound_item(&session, NAME, EntryKind::File), async |_| {
            anyhow::bail!("The desktop app chooser is unavailable.")
        })
        .await
        .unwrap_err();

    assert!(
        failure
            .detail
            .unwrap()
            .contains(&copy.display().to_string())
    );
    assert_eq!(std::fs::read(&copy).unwrap(), b"original");
}

#[tokio::test]
async fn opening_an_item_without_a_captured_binding_is_refused_not_rebound_by_name() {
    let dir = tempfile::tempdir().unwrap();
    let (session, source) = vault_file(dir.path());
    let failure = session
        .clone()
        .open_with_launcher(1, item(NAME, EntryKind::File), async |_| Ok(Launch::Opened))
        .await
        .unwrap_err();

    assert_eq!(failure.summary, "Open the folder again first.");
    assert!(!failure.stale, "{failure:?}");
    assert_eq!(std::fs::read(&source).unwrap(), b"original");
}

#[tokio::test]
async fn an_edit_without_a_captured_binding_is_refused_not_rebound_by_name() {
    let dir = tempfile::tempdir().unwrap();
    let (session, source) = vault_file(dir.path());
    let copy = dir.path().join("copy.txt");
    std::fs::write(&copy, b"edited in the other app").unwrap();
    let file = crate::support::opened_at(1, &copy);
    assert!(file.item.binding.is_none());

    let check = session.clone().check_edit(file.clone()).await;
    let Check::Failed { failure, .. } = check else {
        panic!("an unbound edit must be refused, got {check:?}");
    };
    assert!(!failure.stale, "{failure:?}");
    let failure = session.clone().overwrite(file.clone()).await.unwrap_err();
    assert!(!failure.stale, "{failure:?}");
    let failure = session.clone().plan_keep_edit(file).await.unwrap_err();
    assert_eq!(failure.summary, "Open the folder again first.");
    assert!(!failure.stale, "{failure:?}");

    assert_eq!(std::fs::read(&source).unwrap(), b"original");
}

#[tokio::test]
async fn an_opened_edit_is_refused_after_its_vault_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let (session, source) = vault_file(dir.path());
    let file = session
        .clone()
        .open_with_launcher(
            1,
            bound_item(&session, NAME, EntryKind::File),
            async |path| {
                std::fs::write(&path, b"edited in the other app").unwrap();
                Ok(Launch::Opened)
            },
        )
        .await
        .unwrap()
        .unwrap();
    let replacement = crate::support::replace_vault(&session, dir.path(), "fs-vault").await;
    std::fs::create_dir_all(replacement.join("docs")).unwrap();
    std::fs::write(replacement.join("docs").join(NAME), b"replacement").unwrap();

    let summary = "Didn't change anything: “fs-vault” was removed or replaced.";
    let check = session.clone().check_edit(file.clone()).await;
    let Check::Failed { failure, .. } = check else {
        panic!("saving the edit must be refused, got {check:?}");
    };
    assert!(failure.stale, "{failure:?}");
    assert_eq!(failure.summary, summary);

    let failure = session.clone().overwrite(file.clone()).await.unwrap_err();
    assert!(failure.stale, "{failure:?}");
    assert_eq!(failure.summary, summary);

    let failure = session.clone().plan_keep_edit(file).await.unwrap_err();
    assert!(failure.stale, "{failure:?}");
    assert_eq!(failure.summary, summary);

    assert_eq!(
        std::fs::read(replacement.join("docs").join(NAME)).unwrap(),
        b"replacement"
    );
    assert_eq!(std::fs::read(&source).unwrap(), b"original");
    assert!(
        !replacement.join("docs").join("café notes (2).txt").exists(),
        "Keep Both must not write beside the replacement"
    );
}
