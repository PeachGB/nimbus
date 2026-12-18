use super::*;
use futures::channel::mpsc;

fn drain(receiver: &mut mpsc::UnboundedReceiver<TransferEvent>) -> Vec<TransferEvent> {
    std::iter::from_fn(|| receiver.try_recv().ok()).collect()
}

#[test]
fn byte_counts_are_batched_and_the_rest_is_sent_on_flush() {
    let (sender, mut receiver) = mpsc::unbounded();
    let batch = ProgressBatch::new(sender);
    let progress = batch.progress();
    progress.report(TransferEvent::File {
        path: PathBuf::from("a.txt"),
        size: Some(10),
    });
    progress.report(TransferEvent::Bytes(4));
    progress.report(TransferEvent::Bytes(6));
    assert!(
        matches!(
            drain(&mut receiver).as_slice(),
            [TransferEvent::File { .. }]
        ),
        "the bytes wait for the next batch"
    );

    batch.flush();
    assert!(matches!(
        drain(&mut receiver).as_slice(),
        [TransferEvent::Bytes(10)]
    ));
    batch.flush();
    assert!(drain(&mut receiver).is_empty(), "nothing twice");
}

#[test]
fn a_new_file_sends_the_bytes_batched_for_the_one_before_first() {
    let (sender, mut receiver) = mpsc::unbounded();
    let progress = ProgressBatch::new(sender).progress();
    progress.report(TransferEvent::Bytes(3));
    progress.report(TransferEvent::File {
        path: PathBuf::from("b.txt"),
        size: None,
    });
    assert!(matches!(
        drain(&mut receiver).as_slice(),
        [TransferEvent::Bytes(3), TransferEvent::File { .. }]
    ));
}

#[tokio::test]
async fn keep_both_rebases_the_watcher_and_close_saves_a_later_edit_into_the_new_file() {
    use crate::editing::{Check, Editing};

    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::vault_session(dir.path(), &["fs-vault"]);
    let docs = dir.path().join("fs-vault/docs");
    std::fs::create_dir(&docs).unwrap();
    std::fs::write(docs.join("notes.txt"), b"their contents").unwrap();
    let local = dir.path().join("temp-edits.txt");
    std::fs::write(&local, b"our first edit").unwrap();

    let mut editing = Editing::default();
    let mut file = crate::support::opened_at(editing.next_id(), &local);
    file.item.binding = Some(session.app().bind("fs-vault").unwrap());
    editing.add(file.clone());
    editing.apply(file.id, &Check::ChangedMeanwhile { seen: file.seen });
    let step = session.clone().plan_keep_edit(file.clone()).await.unwrap();
    assert_eq!(step.name, "notes (2).txt");
    let (sender, _) = mpsc::unbounded();
    let StepOutput::EditSaved { baseline, seen } = session
        .clone()
        .run(step, ProgressBatch::new(sender))
        .await
        .unwrap()
    else {
        panic!("Keep Both didn't report its vault object");
    };
    editing.resume_saved(file.id, *baseline, seen);
    assert_eq!(editing.get(file.id).unwrap().path, local);
    assert_eq!(
        std::fs::read(docs.join("notes (2).txt")).unwrap(),
        b"our first edit"
    );

    std::fs::write(&local, b"we kept editing right before closing").unwrap();
    let closed = session
        .close_out(
            editing.start_checks(),
            None,
            super::super::SAVE_WAIT,
            std::future::ready(()),
        )
        .await;
    assert!(matches!(&closed.checks[..], [(_, Check::Saved { .. })]));
    assert_eq!(
        std::fs::read(docs.join("notes.txt")).unwrap(),
        b"their contents"
    );
    assert_eq!(
        std::fs::read(docs.join("notes (2).txt")).unwrap(),
        b"we kept editing right before closing"
    );
}

#[tokio::test]
async fn a_missing_upload_source_does_not_discard_the_rest_of_the_batch() {
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::vault_session(dir.path(), &["destination"]);
    let missing = dir.path().join("missing.txt");
    let existing = dir.path().join("existing.txt");
    std::fs::write(&existing, b"still here").unwrap();

    let destination = bound_root(&session, "destination").await;
    let mut plan = session
        .clone()
        .plan_upload(vec![missing, existing], destination)
        .await
        .unwrap();
    assert_eq!(plan.preparation_failures.len(), 1);
    assert!(plan.preparation_failures[0].summary.contains("missing.txt"));
    let crate::transfer::Next::Done(steps) = plan.advance() else {
        panic!("The remaining source has no clash");
    };
    let [step] = steps.as_slice() else {
        panic!("Only the available source should be uploaded");
    };
    let (sender, _) = mpsc::unbounded();
    session
        .run(step.clone(), ProgressBatch::new(sender))
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(dir.path().join("destination/existing.txt")).unwrap(),
        b"still here"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_download_does_not_offer_to_replace_a_link_to_a_directory() {
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("downloads");
    std::fs::create_dir_all(destination.join("directory")).unwrap();
    std::os::unix::fs::symlink("directory", destination.join("notes.txt")).unwrap();
    let session = crate::support::vault_session(dir.path(), &["fs-vault"]);
    let report = session
        .clone()
        .goto(crate::support::at("fs-vault", "/"))
        .await;
    let location = report.snapshot.location;
    let item = crate::support::item_in(&location, "notes.txt", crate::browser::EntryKind::File);
    let mut plan = session
        .clone()
        .plan(
            Kind::Download,
            vec![Source::Vault(item)],
            Dest::Local(destination),
        )
        .await
        .unwrap();
    assert!(matches!(
        plan.advance(),
        crate::transfer::Next::Ask(crate::transfer::Conflict {
            can_replace: false,
            ..
        })
    ));
}

async fn bound_root(session: &Session, vault: &str) -> Location {
    let report = session.clone().goto(Location::vault_root(vault)).await;
    assert_eq!(report.failure, None, "navigating to {vault}");
    report.snapshot.location
}

async fn planned(session: &Session, kind: Kind, sources: Vec<Source>, dest: Dest) -> Vec<Step> {
    let mut plan = session.clone().plan(kind, sources, dest).await.unwrap();
    match plan.advance() {
        crate::transfer::Next::Done(steps) => steps,
        other => panic!("expected a finished plan, got {other:?}"),
    }
}

async fn run_stale(session: &Session, step: Step) -> Failure {
    let (sender, _receiver) = mpsc::unbounded();
    session
        .clone()
        .run(step, ProgressBatch::new(sender))
        .await
        .expect_err("the replaced vault must refuse the step")
}

fn assert_stale(failure: &Failure, vault: &str) {
    assert!(failure.stale, "{failure:?}");
    assert_eq!(
        failure.summary,
        format!("Didn't change anything: “{vault}” was removed or replaced.")
    );
}

#[tokio::test]
async fn deleting_a_file_item_refuses_a_nonempty_folder_that_replaced_it() {
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::vault_session(dir.path(), &["fs-vault"]);
    std::fs::write(dir.path().join("fs-vault/victim.txt"), b"was a file").unwrap();
    let root = bound_root(&session, "fs-vault").await;
    let step = Step {
        op: Op::Delete {
            item: crate::support::item_in(&root, "victim.txt", crate::browser::EntryKind::File),
        },
        name: "victim.txt".into(),
        force: false,
    };

    // After the item was listed as a file, the path became a non-empty folder.
    std::fs::remove_file(dir.path().join("fs-vault/victim.txt")).unwrap();
    std::fs::create_dir(dir.path().join("fs-vault/victim.txt")).unwrap();
    std::fs::write(dir.path().join("fs-vault/victim.txt/keep.txt"), b"keep").unwrap();

    let (sender, _receiver) = mpsc::unbounded();
    let failure = session
        .clone()
        .run(step, ProgressBatch::new(sender))
        .await
        .expect_err("deleting a confirmed file must refuse a folder that replaced it");
    let detail = failure.detail.clone().unwrap_or_default();
    assert!(
        detail.contains("was a file when you confirmed deleting it and is now a folder"),
        "{failure:?}"
    );
    assert!(dir.path().join("fs-vault/victim.txt").is_dir());
    assert_eq!(
        std::fs::read(dir.path().join("fs-vault/victim.txt/keep.txt")).unwrap(),
        b"keep"
    );
}

#[tokio::test]
async fn deleting_a_folder_item_still_removes_it_with_its_contents() {
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::vault_session(dir.path(), &["fs-vault"]);
    let folder = dir.path().join("fs-vault/docs");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("inside.txt"), b"inside").unwrap();
    let root = bound_root(&session, "fs-vault").await;
    let step = Step {
        op: Op::Delete {
            item: crate::support::item_in(&root, "docs", crate::browser::EntryKind::Folder),
        },
        name: "docs".into(),
        force: false,
    };

    let (sender, _receiver) = mpsc::unbounded();
    session
        .clone()
        .run(step, ProgressBatch::new(sender))
        .await
        .unwrap();
    assert!(!folder.exists());
}

#[tokio::test]
async fn a_planned_delete_is_refused_after_its_vault_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::vault_session(dir.path(), &["A"]);
    std::fs::write(dir.path().join("A/victim.txt"), b"original").unwrap();
    let a = bound_root(&session, "A").await;
    let step = Step {
        op: Op::Delete {
            item: crate::support::item_in(&a, "victim.txt", crate::browser::EntryKind::File),
        },
        name: "victim.txt".into(),
        force: false,
    };

    let replacement = crate::support::replace_vault(&session, dir.path(), "A").await;
    std::fs::write(replacement.join("victim.txt"), b"replacement").unwrap();
    let failure = run_stale(&session, step).await;

    assert_stale(&failure, "A");
    assert_eq!(
        std::fs::read(dir.path().join("A/victim.txt")).unwrap(),
        b"original"
    );
    assert_eq!(
        std::fs::read(replacement.join("victim.txt")).unwrap(),
        b"replacement"
    );
}

#[tokio::test]
async fn copy_and_move_from_a_replaced_source_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::vault_session(dir.path(), &["A", "B"]);
    std::fs::write(dir.path().join("A/copy.txt"), b"original-copy").unwrap();
    std::fs::write(dir.path().join("A/move.txt"), b"original-move").unwrap();
    let a = bound_root(&session, "A").await;
    let b = bound_root(&session, "B").await;
    let copy = planned(
        &session,
        Kind::Copy,
        vec![Source::Vault(crate::support::item_in(
            &a,
            "copy.txt",
            crate::browser::EntryKind::File,
        ))],
        Dest::Vault(b.clone()),
    )
    .await
    .pop()
    .unwrap();
    let move_step = planned(
        &session,
        Kind::Move,
        vec![Source::Vault(crate::support::item_in(
            &a,
            "move.txt",
            crate::browser::EntryKind::File,
        ))],
        Dest::Vault(b),
    )
    .await
    .pop()
    .unwrap();

    let replacement = crate::support::replace_vault(&session, dir.path(), "A").await;
    std::fs::write(replacement.join("copy.txt"), b"replacement-copy").unwrap();
    std::fs::write(replacement.join("move.txt"), b"replacement-move").unwrap();
    assert_stale(&run_stale(&session, copy).await, "A");
    assert_stale(&run_stale(&session, move_step).await, "A");

    assert_eq!(
        std::fs::read(dir.path().join("A/copy.txt")).unwrap(),
        b"original-copy"
    );
    assert_eq!(
        std::fs::read(dir.path().join("A/move.txt")).unwrap(),
        b"original-move"
    );
    assert_eq!(
        std::fs::read(replacement.join("copy.txt")).unwrap(),
        b"replacement-copy"
    );
    assert_eq!(
        std::fs::read(replacement.join("move.txt")).unwrap(),
        b"replacement-move"
    );
    assert!(!dir.path().join("B/copy.txt").exists());
    assert!(!dir.path().join("B/move.txt").exists());
}

#[tokio::test]
async fn copy_and_move_into_a_replaced_destination_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::vault_session(dir.path(), &["A", "B"]);
    std::fs::write(dir.path().join("B/copy.txt"), b"source-copy").unwrap();
    std::fs::write(dir.path().join("B/move.txt"), b"source-move").unwrap();
    let a = bound_root(&session, "A").await;
    let b = bound_root(&session, "B").await;
    let copy = planned(
        &session,
        Kind::Copy,
        vec![Source::Vault(crate::support::item_in(
            &b,
            "copy.txt",
            crate::browser::EntryKind::File,
        ))],
        Dest::Vault(a.clone()),
    )
    .await
    .pop()
    .unwrap();
    let move_step = planned(
        &session,
        Kind::Move,
        vec![Source::Vault(crate::support::item_in(
            &b,
            "move.txt",
            crate::browser::EntryKind::File,
        ))],
        Dest::Vault(a),
    )
    .await
    .pop()
    .unwrap();

    let replacement = crate::support::replace_vault(&session, dir.path(), "A").await;
    std::fs::write(replacement.join("keep.txt"), b"replacement-keep").unwrap();
    assert_stale(&run_stale(&session, copy).await, "A");
    assert_stale(&run_stale(&session, move_step).await, "A");

    assert_eq!(
        std::fs::read(dir.path().join("B/copy.txt")).unwrap(),
        b"source-copy"
    );
    assert_eq!(
        std::fs::read(dir.path().join("B/move.txt")).unwrap(),
        b"source-move"
    );
    assert_eq!(
        std::fs::read(replacement.join("keep.txt")).unwrap(),
        b"replacement-keep"
    );
    assert!(!replacement.join("copy.txt").exists());
    assert!(!replacement.join("move.txt").exists());
    assert!(!dir.path().join("A/copy.txt").exists());
    assert!(!dir.path().join("A/move.txt").exists());
}

#[tokio::test]
async fn a_planned_upload_is_refused_after_its_destination_vault_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::vault_session(dir.path(), &["A"]);
    let local = dir.path().join("upload.txt");
    std::fs::write(&local, b"local-upload").unwrap();
    let a = bound_root(&session, "A").await;
    let step = planned(
        &session,
        Kind::Upload,
        vec![Source::Local {
            path: local.clone(),
            is_folder: false,
        }],
        Dest::Vault(a),
    )
    .await
    .pop()
    .unwrap();

    let replacement = crate::support::replace_vault(&session, dir.path(), "A").await;
    std::fs::write(replacement.join("keep.txt"), b"replacement-keep").unwrap();
    let failure = run_stale(&session, step).await;

    assert_stale(&failure, "A");
    assert_eq!(std::fs::read(&local).unwrap(), b"local-upload");
    assert_eq!(
        std::fs::read(replacement.join("keep.txt")).unwrap(),
        b"replacement-keep"
    );
    assert!(!replacement.join("upload.txt").exists());
    assert!(!dir.path().join("A/upload.txt").exists());
}

#[tokio::test]
async fn a_planned_download_is_refused_after_its_source_vault_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::vault_session(dir.path(), &["A"]);
    std::fs::create_dir(dir.path().join("A/docs")).unwrap();
    std::fs::write(dir.path().join("A/docs/notes.txt"), b"original").unwrap();
    let downloads = dir.path().join("downloads");
    std::fs::create_dir(&downloads).unwrap();
    let a = bound_root(&session, "A").await;
    let item = crate::support::item_in(
        &a.child("docs"),
        "notes.txt",
        crate::browser::EntryKind::File,
    );
    let step = planned(
        &session,
        Kind::Download,
        vec![Source::Vault(item)],
        Dest::Local(downloads.clone()),
    )
    .await
    .pop()
    .unwrap();

    let replacement = crate::support::replace_vault(&session, dir.path(), "A").await;
    std::fs::create_dir(replacement.join("docs")).unwrap();
    std::fs::write(replacement.join("docs/notes.txt"), b"replacement").unwrap();
    let failure = run_stale(&session, step).await;

    assert_stale(&failure, "A");
    assert_eq!(
        std::fs::read(dir.path().join("A/docs/notes.txt")).unwrap(),
        b"original"
    );
    assert_eq!(
        std::fs::read(replacement.join("docs/notes.txt")).unwrap(),
        b"replacement"
    );
    assert!(!downloads.join("notes.txt").exists());
}

#[tokio::test]
async fn rename_new_folder_and_new_file_are_refused_after_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::vault_session(dir.path(), &["A"]);
    std::fs::write(dir.path().join("A/victim.txt"), b"original").unwrap();
    let a = bound_root(&session, "A").await;
    let rename = Step {
        op: Op::Rename {
            item: crate::support::item_in(&a, "victim.txt", crate::browser::EntryKind::File),
        },
        name: "renamed.txt".into(),
        force: false,
    };
    let new_folder = Step {
        op: Op::NewFolder { dest: a.clone() },
        name: "new-folder".into(),
        force: false,
    };
    let new_file = Step {
        op: Op::NewFile { dest: a },
        name: "new-file.txt".into(),
        force: false,
    };

    let replacement = crate::support::replace_vault(&session, dir.path(), "A").await;
    std::fs::write(replacement.join("victim.txt"), b"replacement").unwrap();
    assert_stale(&run_stale(&session, rename).await, "A");
    assert_stale(&run_stale(&session, new_folder).await, "A");
    assert_stale(&run_stale(&session, new_file).await, "A");

    assert_eq!(
        std::fs::read(dir.path().join("A/victim.txt")).unwrap(),
        b"original"
    );
    assert!(!dir.path().join("A/renamed.txt").exists());
    assert!(!dir.path().join("A/new-folder").exists());
    assert!(!dir.path().join("A/new-file.txt").exists());
    assert_eq!(
        std::fs::read(replacement.join("victim.txt")).unwrap(),
        b"replacement"
    );
    assert!(!replacement.join("renamed.txt").exists());
    assert!(!replacement.join("new-folder").exists());
    assert!(!replacement.join("new-file.txt").exists());
}

#[tokio::test]
async fn a_paste_batch_never_touches_a_replaced_vault() {
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::vault_session(dir.path(), &["A", "B"]);
    for name in ["a.txt", "b.txt", "c.txt"] {
        std::fs::write(dir.path().join("A").join(name), format!("original {name}")).unwrap();
    }
    let a = bound_root(&session, "A").await;
    let b = bound_root(&session, "B").await;
    let sources = ["a.txt", "b.txt", "c.txt"]
        .into_iter()
        .map(|name| {
            Source::Vault(crate::support::item_in(
                &a,
                name,
                crate::browser::EntryKind::File,
            ))
        })
        .collect();
    let steps = planned(&session, Kind::Move, sources, Dest::Vault(b)).await;
    assert_eq!(steps.len(), 3);

    let replacement = crate::support::replace_vault(&session, dir.path(), "A").await;
    for name in ["a.txt", "b.txt", "c.txt"] {
        std::fs::write(replacement.join(name), format!("replacement {name}")).unwrap();
    }
    for step in steps {
        assert_stale(&run_stale(&session, step).await, "A");
    }

    for name in ["a.txt", "b.txt", "c.txt"] {
        assert_eq!(
            std::fs::read_to_string(dir.path().join("A").join(name)).unwrap(),
            format!("original {name}")
        );
        assert_eq!(
            std::fs::read_to_string(replacement.join(name)).unwrap(),
            format!("replacement {name}")
        );
        assert!(!dir.path().join("B").join(name).exists());
    }
}

#[tokio::test]
async fn a_move_captured_before_a_same_path_reload_never_touches_the_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::vault_session(dir.path(), &["A", "B"]);
    std::fs::write(dir.path().join("A/notes"), b"original").unwrap();
    let b = bound_root(&session, "B").await;
    // A restored tab that reused the startup listing has no captured binding yet; this is
    // the Cut that was taken from vault A before its config was edited.
    let source = crate::browser::Item {
        vault: "A".to_string(),
        binding: None,
        path: PathBuf::from("/notes"),
        name: "notes".to_string(),
        kind: crate::browser::EntryKind::File,
    };
    let replacement = dir.path().join("A-replacement");
    std::fs::create_dir(&replacement).unwrap();
    std::fs::write(replacement.join("notes"), b"replacement").unwrap();
    crate::support::reload_vault_config(&dir.path().join("A.toml"), "A", &replacement);
    let change = session.clone().add_vault(dir.path().join("A.toml")).await;
    assert_eq!(change.result.unwrap(), "A");

    let failure = session
        .clone()
        .plan(Kind::Move, vec![Source::Vault(source)], Dest::Vault(b))
        .await
        .expect_err("the unbound cut must be refused, not retargeted to the replacement");
    assert_eq!(failure.summary, "Open the folder again first.");
    assert!(!failure.stale, "{failure:?}");
    assert_eq!(
        std::fs::read(dir.path().join("A/notes")).unwrap(),
        b"original"
    );
    assert_eq!(
        std::fs::read(replacement.join("notes")).unwrap(),
        b"replacement"
    );
    assert!(!dir.path().join("B/notes").exists());
}

#[tokio::test]
async fn a_plan_with_an_unbound_destination_is_refused_not_bound_by_name() {
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::vault_session(dir.path(), &["A", "B"]);
    std::fs::write(dir.path().join("A/notes"), b"original").unwrap();
    let b = bound_root(&session, "B").await;
    let source = crate::support::item_in(&b, "notes", crate::browser::EntryKind::File);
    std::fs::write(dir.path().join("B/notes"), b"source").unwrap();
    let replacement = dir.path().join("A-replacement");
    std::fs::create_dir(&replacement).unwrap();
    std::fs::write(replacement.join("notes"), b"replacement").unwrap();
    crate::support::reload_vault_config(&dir.path().join("A.toml"), "A", &replacement);
    let change = session.clone().add_vault(dir.path().join("A.toml")).await;
    assert_eq!(change.replaced.as_deref(), Some("A"));

    let failure = session
        .clone()
        .plan(
            Kind::Copy,
            vec![Source::Vault(source)],
            Dest::Vault(Location::vault_root("A")),
        )
        .await
        .expect_err("an unbound destination must be refused");
    assert_eq!(failure.summary, "Open the folder again first.");
    assert!(!failure.stale, "{failure:?}");
    assert_eq!(
        std::fs::read(replacement.join("notes")).unwrap(),
        b"replacement"
    );
}

#[tokio::test]
async fn a_queued_move_and_delete_planned_before_a_same_path_reload_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::vault_session(dir.path(), &["A", "B"]);
    std::fs::write(dir.path().join("A/notes"), b"original").unwrap();
    let a = bound_root(&session, "A").await;
    let b = bound_root(&session, "B").await;
    let item = crate::support::item_in(&a, "notes", crate::browser::EntryKind::File);
    let delete = Step {
        op: Op::Delete { item: item.clone() },
        name: "notes".into(),
        force: false,
    };
    let move_step = planned(
        &session,
        Kind::Move,
        vec![Source::Vault(item)],
        Dest::Vault(b),
    )
    .await
    .pop()
    .unwrap();

    let replacement = dir.path().join("A-replacement");
    std::fs::create_dir(&replacement).unwrap();
    std::fs::write(replacement.join("notes"), b"replacement").unwrap();
    crate::support::reload_vault_config(&dir.path().join("A.toml"), "A", &replacement);
    let change = session.clone().add_vault(dir.path().join("A.toml")).await;
    assert_eq!(change.replaced.as_deref(), Some("A"));

    assert_stale(&run_stale(&session, delete).await, "A");
    assert_stale(&run_stale(&session, move_step).await, "A");
    assert_eq!(
        std::fs::read(dir.path().join("A/notes")).unwrap(),
        b"original"
    );
    assert_eq!(
        std::fs::read(replacement.join("notes")).unwrap(),
        b"replacement"
    );
    assert!(!dir.path().join("B/notes").exists());
}

#[tokio::test]
async fn unchanged_registration_still_works_and_navigating_again_binds_the_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::vault_session(dir.path(), &["A", "B"]);
    std::fs::write(dir.path().join("A/a.txt"), b"original").unwrap();
    let a = bound_root(&session, "A").await;
    let b = bound_root(&session, "B").await;
    let step = planned(
        &session,
        Kind::Copy,
        vec![Source::Vault(crate::support::item_in(
            &a,
            "a.txt",
            crate::browser::EntryKind::File,
        ))],
        Dest::Vault(b.clone()),
    )
    .await
    .pop()
    .unwrap();
    let (sender, _receiver) = mpsc::unbounded();
    session
        .clone()
        .run(step, ProgressBatch::new(sender))
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(dir.path().join("B/a.txt")).unwrap(),
        b"original"
    );

    let replacement = crate::support::replace_vault(&session, dir.path(), "A").await;
    std::fs::write(replacement.join("new.txt"), b"replacement").unwrap();
    let navigated = session.clone().goto(Location::vault_root("A")).await;
    assert_eq!(navigated.failure, None);
    let new_a = navigated.snapshot.location;
    assert_eq!(new_a.vault.as_deref(), Some("A"));
    assert_ne!(new_a.binding, a.binding);
    let names: Vec<_> = navigated
        .snapshot
        .listing
        .unwrap()
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    assert_eq!(names, ["new.txt"]);

    let step = planned(
        &session,
        Kind::Copy,
        vec![Source::Vault(crate::support::item_in(
            &new_a,
            "new.txt",
            crate::browser::EntryKind::File,
        ))],
        Dest::Vault(b),
    )
    .await
    .pop()
    .unwrap();
    let (sender, _receiver) = mpsc::unbounded();
    session
        .clone()
        .run(step, ProgressBatch::new(sender))
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(dir.path().join("B/new.txt")).unwrap(),
        b"replacement"
    );
}
