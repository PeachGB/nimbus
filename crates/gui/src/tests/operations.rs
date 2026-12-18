use super::*;
use crate::browser::{EntryKind, Item};
use crate::support::{SlowBlock, fs_vault, report, slow_vault, vault_session};
use crate::transfer::{Clipboard, Dest, Kind, Op, Source};
use gpui::{TestAppContext, VisualTestContext};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn source(name: &str) -> Item {
    Item {
        vault: "source".to_owned(),
        binding: None,
        path: Path::new("/").join(name),
        name: name.to_owned(),
        kind: EntryKind::File,
    }
}

fn open_workspace<'a>(
    cx: &'a mut TestAppContext,
    dir: &Path,
    session: Session,
) -> (Entity<Workspace>, &'a mut VisualTestContext) {
    // These integration tests deliberately use the real Tokio bridge and filesystem, whose
    // completions wake the GPUI scheduler from another thread.
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
    let slot = std::rc::Rc::new(std::cell::RefCell::new(None));
    let slot_for_view = slot.clone();
    let themes = dir.join("themes");
    let (_root, cx) = cx.add_window_view(move |window, cx| {
        let workspace = cx.new(|cx| {
            Workspace::with_themes(
                session,
                report(Location::home(), Vec::new()),
                None,
                None,
                themes,
                window,
                cx,
            )
        });
        *slot_for_view.borrow_mut() = Some(workspace.clone());
        gpui_component::Root::new(workspace, window, cx)
    });
    let workspace = slot.borrow_mut().take().unwrap();
    (workspace, cx)
}

fn workspace<'a>(
    cx: &'a mut TestAppContext,
    dir: &Path,
) -> (Entity<Workspace>, &'a mut VisualTestContext) {
    let session = vault_session(dir, &["source", "dest"]);
    open_workspace(cx, dir, session)
}

fn upload_step(local: PathBuf, dest: &Location, name: &str) -> Step {
    Step {
        op: Op::Upload {
            local,
            dest: dest.clone(),
        },
        name: name.into(),
        force: false,
    }
}

fn session_with(dir: &Path, vaults: Vec<nimbus_vault::vault::Vault>) -> Session {
    Session::new(nimbus_core::app::App::with_vaults(dir.join("session.toml"), vaults).unwrap())
}

fn bound_root(session: &Session, vault: &str) -> Location {
    Location {
        vault: Some(vault.into()),
        binding: Some(session.app().bind(vault).unwrap()),
        path: PathBuf::from("/"),
    }
}

struct SlowUploadCase<'a> {
    workspace: Entity<Workspace>,
    cx: &'a mut VisualTestContext,
    started: std::sync::Arc<tokio::sync::Semaphore>,
    release: std::sync::Arc<tokio::sync::Notify>,
    root: PathBuf,
}

fn slow_two_file_upload_case<'a>(cx: &'a mut TestAppContext, dir: &Path) -> SlowUploadCase<'a> {
    let slow_root = dir.join("slow");
    std::fs::create_dir(&slow_root).unwrap();
    let first = dir.join("first.txt");
    let second = dir.join("second.txt");
    std::fs::write(&first, b"first").unwrap();
    std::fs::write(&second, b"second").unwrap();
    let slow = slow_vault("slow", &slow_root, SlowBlock::Send);
    let session = session_with(dir, vec![slow.vault]);
    let dest = bound_root(&session, "slow");
    let (workspace, cx) = open_workspace(cx, dir, session);
    let steps = vec![
        upload_step(first, &dest, "first.txt"),
        upload_step(second, &dest, "second.txt"),
    ];
    cx.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.enqueue("Uploading 2 items".into(), steps, None, window, cx);
        });
    });
    wait_for(cx, |_| slow.started.available_permits() > 0);
    slow.started.try_acquire().unwrap().forget();
    SlowUploadCase {
        workspace,
        cx,
        started: slow.started,
        release: slow.release,
        root: slow_root,
    }
}

struct KeepBothCase<'a> {
    _dir: tempfile::TempDir,
    workspace: Entity<Workspace>,
    cx: &'a mut VisualTestContext,
    started: std::sync::Arc<tokio::sync::Semaphore>,
    release: std::sync::Arc<tokio::sync::Notify>,
    root: PathBuf,
    local: PathBuf,
    dest: Location,
    file: crate::editing::OpenedFile,
    id: u64,
}

fn slow_keep_both_case<'a>(cx: &'a mut TestAppContext, block: SlowBlock) -> KeepBothCase<'a> {
    let dir = tempfile::tempdir().unwrap();
    let slow_root = dir.path().join("slow");
    std::fs::create_dir(&slow_root).unwrap();
    std::fs::write(slow_root.join("notes.txt"), b"their contents").unwrap();
    let local = dir.path().join("local-notes.txt");
    std::fs::write(&local, b"first edit").unwrap();
    let slow = slow_vault("slow", &slow_root, block);
    let session = session_with(dir.path(), vec![slow.vault]);
    let dest = bound_root(&session, "slow");
    let binding = dest.binding.clone().unwrap();
    let id = 1;
    let mut file = crate::support::opened_at(id, &local);
    file.item = Item {
        vault: "slow".into(),
        binding: Some(binding),
        path: PathBuf::from("/notes.txt"),
        name: "notes.txt".into(),
        kind: EntryKind::File,
    };
    let (workspace, cx) = open_workspace(cx, dir.path(), session);
    KeepBothCase {
        _dir: dir,
        workspace,
        cx,
        started: slow.started,
        release: slow.release,
        root: slow_root,
        local,
        dest,
        file,
        id,
    }
}

/// The GPUI executor can be parked while Tokio is still doing I/O on another thread.
fn wait_for(cx: &mut VisualTestContext, mut ready: impl FnMut(&mut VisualTestContext) -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        if ready(cx) {
            return;
        }
        assert!(Instant::now() < end, "the transfer didn't finish");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Asserts the window stays open while pumping the event loop for `duration`.
fn window_stays_open_for(cx: &VisualTestContext, duration: Duration, why: &str) {
    let pause = Instant::now() + duration;
    while Instant::now() < pause {
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 1, "{why}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[gpui::test]
fn a_cross_vault_paste_moves_existing_items_and_keeps_failed_cut_items(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (workspace, cx) = workspace(cx, dir.path());
    std::fs::write(dir.path().join("source/good.txt"), b"good").unwrap();
    let mut good = source("good.txt");
    let mut missing = source("missing.txt");
    let model = cx.read(|cx| workspace.read(cx).model.clone());
    let binding = cx.read(|cx| model.read(cx).session.app().bind("source").unwrap());
    let dest = Location::vault_root("dest")
        .with_binding(cx.read(|cx| model.read(cx).session.app().bind("dest").unwrap()));
    good.binding = Some(binding.clone());
    missing.binding = Some(binding);
    cx.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.new_browser(true, window, cx);
            let browsers = this.browsers(cx);
            panels::navigate(
                browsers[0].as_ref(),
                Location::vault_root("source"),
                window,
                cx,
            );
            panels::navigate(
                browsers[1].as_ref(),
                Location::vault_root("dest"),
                window,
                cx,
            );
        });
        let paste = model.update(cx, |model, _| {
            model.set_clipboard(Clipboard {
                items: vec![good, missing.clone()],
                cut: true,
            });
            let (version, clipboard) = model.clipboard().unwrap();
            Operation::Plan {
                kind: Kind::Move,
                sources: clipboard.items.iter().cloned().map(Source::Vault).collect(),
                dest: Dest::Vault(dest.clone()),
                cut: Some(version),
            }
        });
        workspace.update(cx, |workspace, cx| {
            workspace.operate(paste.clone(), window, cx);
            workspace.operate(paste, window, cx);
        });
    });
    wait_for(cx, |cx| {
        cx.read(|cx| {
            model
                .read(cx)
                .activity
                .newest_first()
                .any(|entry| entry.summary.contains("1 of 2 items completed"))
        })
    });
    assert_eq!(
        std::fs::read(dir.path().join("dest/good.txt")).unwrap(),
        b"good"
    );
    assert!(!dir.path().join("source/good.txt").exists());
    cx.read(|cx| {
        let model = model.read(cx);
        assert_eq!(model.clipboard().unwrap().1.items, [missing]);
        assert_eq!(model.activity.unseen_errors(), 1);
        assert!(
            model
                .activity
                .newest_first()
                .any(|entry| { entry.summary == "A paste is already moving those items." })
        );
        let error = model
            .activity
            .newest_first()
            .find(|entry| entry.level == Level::Error)
            .unwrap();
        assert!(error.summary.contains("missing.txt"));
    });
}

#[gpui::test]
fn transfer_progress_reaches_the_panel_model(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (workspace, cx) = workspace(cx, dir.path());
    cx.update(|_, cx| {
        workspace.update(cx, |workspace, cx| {
            let id = workspace.model.update(cx, |model, _| {
                model
                    .jobs
                    .push(
                        "Uploading one item".into(),
                        vec![Step {
                            op: crate::transfer::Op::NewFile {
                                dest: Location::vault_root("dest"),
                            },
                            name: "notes.txt".into(),
                            force: false,
                        }],
                    )
                    .unwrap()
            });
            workspace.report_progress(
                id,
                TransferEvent::Total {
                    files: 1,
                    bytes: Some(4),
                },
                cx,
            );
            workspace.report_progress(
                id,
                TransferEvent::File {
                    path: "notes.txt".into(),
                    size: Some(4),
                },
                cx,
            );
            workspace.report_progress(id, TransferEvent::Bytes(2), cx);
            let job = workspace.model.read(cx).jobs.running().unwrap();
            assert_eq!(job.fraction(), 0.5);
            assert_eq!(job.file.as_ref().unwrap().name, "notes.txt");
        });
    });
}

#[gpui::test]
fn closing_checks_again_after_an_already_running_edit_check(cx: &mut TestAppContext) {
    use crate::editing::Check;
    use nimbus_vault::object::{Metadata, Object, ObjectId};

    let dir = tempfile::tempdir().unwrap();
    let (workspace, cx) = workspace(cx, dir.path());
    let vault_file = dir.path().join("source/notes.txt");
    std::fs::write(&vault_file, b"original").unwrap();
    let original = std::fs::metadata(&vault_file).unwrap();
    let local = dir.path().join("open-copy.txt");
    std::fs::write(&local, b"changed just before closing").unwrap();

    cx.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            let id = workspace.editing.next_id();
            let mut file = crate::support::opened_at(id, &local);
            file.item = source("notes.txt");
            file.item.binding = Some(
                workspace
                    .model
                    .read(cx)
                    .session
                    .app()
                    .bind("source")
                    .unwrap(),
            );
            file.baseline = Object::Leaf {
                id: ObjectId::from("notes.txt"),
                name: "notes.txt".into(),
                meta: Metadata {
                    size: Some(original.len()),
                    modified: Some(original.modified().unwrap().into()),
                    ..Metadata::new()
                },
            };
            workspace.editing.add(file);
            assert_eq!(workspace.editing.start_checks().len(), 1);

            assert!(!workspace.request_close(window, cx));
            assert!(workspace.close_waiter.is_some());
            workspace.apply_edit_check(id, Check::Unchanged, cx);
        });
    });
    wait_for(cx, |_| {
        std::fs::read(&vault_file).unwrap() == b"changed just before closing"
    });
    assert_eq!(
        std::fs::read(local).unwrap(),
        b"changed just before closing"
    );
}

#[gpui::test]
fn closing_keeps_the_window_open_while_a_write_is_still_in_flight(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let slow_root = dir.path().join("slow");
    let other_root = dir.path().join("other");
    std::fs::create_dir(&slow_root).unwrap();
    std::fs::create_dir(&other_root).unwrap();
    std::fs::write(slow_root.join("notes.txt"), b"old").unwrap();
    let slow = slow_vault("slow", &slow_root, SlowBlock::Send);
    let app = nimbus_core::app::App::with_vaults(
        dir.path().join("session.toml"),
        vec![slow.vault, fs_vault("other", &other_root)],
    )
    .unwrap();
    let session = Session::new(app);
    let handle = session.app();
    let slow_binding = handle.bind("slow").unwrap();

    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
    let _writing = cx.update(|cx| {
        crate::runtime::spawn(cx, async move {
            handle
                .write_object_bytes_in(
                    &slow_binding,
                    nimbus_vault::object::ObjectId::from("notes.txt"),
                    b"new".to_vec(),
                )
                .await
        })
    });
    let (workspace, cx) = cx.add_window_view(|window, cx| {
        Workspace::with_themes(
            session,
            report(Location::home(), Vec::new()),
            None,
            None,
            dir.path().join("themes"),
            window,
            cx,
        )
    });
    wait_for(cx, |_| slow.started.available_permits() > 0);

    cx.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.closing = Closing::Saving;
            this.save_before_close(Duration::from_millis(50), window, cx);
        });
    });
    wait_for(cx, |cx| {
        cx.read(|cx| workspace.read(cx).closing == Closing::SaveFailed)
    });
    assert_eq!(cx.windows().len(), 1, "the window stays open while busy");

    slow.release.notify_one();
    wait_for(cx, |_| {
        std::fs::read(slow_root.join("notes.txt")).unwrap_or_default() == b"new"
    });
    assert_eq!(std::fs::read(slow_root.join("notes.txt")).unwrap(), b"new");
}

#[gpui::test]
fn closing_waits_for_every_queued_step_before_removing_the_window(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let SlowUploadCase {
        workspace,
        cx,
        started,
        release,
        root: slow_root,
    } = slow_two_file_upload_case(cx, dir.path());

    cx.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            assert!(!workspace.request_close(window, cx));
        });
    });
    cx.run_until_parked();
    assert_eq!(
        cx.windows().len(),
        1,
        "the window stays open while the first step runs"
    );
    assert!(
        cx.read(|cx| !workspace.read(cx).model.read(cx).jobs.is_idle()),
        "the job is still queued"
    );

    release.notify_one();
    wait_for(cx, |_| started.available_permits() > 0);
    // Hold the second step blocked long enough for a close that only waited for the write
    // gate to win it between steps and remove the window.
    window_stays_open_for(
        cx,
        Duration::from_millis(200),
        "the window stays open while the second step runs",
    );
    release.notify_one();
    wait_for(cx, |cx| cx.windows().is_empty());
    assert_eq!(
        std::fs::read(slow_root.join("first.txt")).unwrap(),
        b"first"
    );
    assert_eq!(
        std::fs::read(slow_root.join("second.txt")).unwrap(),
        b"second"
    );
}

#[gpui::test]
fn a_queue_that_outlasts_the_close_deadline_keeps_the_window_and_continues(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let SlowUploadCase {
        workspace,
        cx,
        started,
        release,
        root: slow_root,
    } = slow_two_file_upload_case(cx, dir.path());

    cx.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.closing = Closing::Saving;
            this.save_before_close(Duration::from_millis(50), window, cx);
        });
    });
    wait_for(cx, |cx| {
        cx.read(|cx| workspace.read(cx).closing == Closing::SaveFailed)
    });
    assert_eq!(
        cx.windows().len(),
        1,
        "the window stays open when the queue outlasts the deadline"
    );
    cx.read(|cx| {
        let model = workspace.read(cx).model.read(cx);
        assert!(model.activity.newest_first().any(|entry| {
            entry.summary
                == "Some file actions haven't finished. Let them finish before closing; \
                        closing again stops them."
        }));
        assert!(!model.jobs.is_idle(), "the queue is still running");
    });

    release.notify_one();
    wait_for(cx, |_| started.available_permits() > 0);
    assert_eq!(cx.windows().len(), 1, "the failed close stays open");
    release.notify_one();
    wait_for(cx, |cx| {
        cx.read(|cx| workspace.read(cx).model.read(cx).jobs.is_idle())
    });
    assert_eq!(cx.windows().len(), 1, "the failed close stays open");
    assert_eq!(
        cx.read(|cx| workspace.read(cx).closing),
        Closing::SaveFailed,
        "a queue that merely settles leaves the next close its one brief retry"
    );
    assert_eq!(
        std::fs::read(slow_root.join("first.txt")).unwrap(),
        b"first"
    );
    assert_eq!(
        std::fs::read(slow_root.join("second.txt")).unwrap(),
        b"second"
    );
}

#[gpui::test]
fn the_final_try_exits_even_while_the_queue_is_still_busy(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let SlowUploadCase {
        workspace,
        cx,
        release,
        ..
    } = slow_two_file_upload_case(cx, dir.path());

    cx.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.closing = Closing::FinalSave;
            this.save_before_close(Duration::from_millis(50), window, cx);
        });
    });
    // The first step is never released before this: a stuck vault can't hold the window.
    wait_for(cx, |cx| cx.windows().is_empty());
    release.notify_one();
}

#[gpui::test]
fn closing_waits_while_a_plan_is_still_preparing(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let source_root = dir.path().join("source");
    let slow_root = dir.path().join("slow");
    std::fs::create_dir(&source_root).unwrap();
    std::fs::create_dir(&slow_root).unwrap();
    std::fs::write(source_root.join("notes.txt"), b"hello").unwrap();
    let slow = slow_vault("slow", &slow_root, SlowBlock::List);
    let session = session_with(
        dir.path(),
        vec![fs_vault("source", &source_root), slow.vault],
    );
    let item = Item {
        vault: "source".into(),
        binding: Some(session.app().bind("source").unwrap()),
        path: PathBuf::from("/notes.txt"),
        name: "notes.txt".into(),
        kind: EntryKind::File,
    };
    let dest = bound_root(&session, "slow");
    let (workspace, cx) = open_workspace(cx, dir.path(), session);
    cx.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.operate(
                Operation::Plan {
                    kind: Kind::Copy,
                    sources: vec![Source::Vault(item)],
                    dest: Dest::Vault(dest),
                    cut: None,
                },
                window,
                cx,
            );
        });
    });
    wait_for(cx, |_| slow.started.available_permits() > 0);
    assert_eq!(cx.read(|cx| workspace.read(cx).preparing_transfers), 1);
    assert!(cx.read(|cx| workspace.read(cx).model.read(cx).jobs.is_idle()));

    cx.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            assert!(!this.request_close(window, cx));
        });
    });
    // Give a wrongly unguarded close time to save and remove the window.
    window_stays_open_for(
        cx,
        Duration::from_millis(100),
        "the window stays open while the plan is preparing",
    );

    slow.release.notify_one();
    wait_for(cx, |cx| cx.windows().is_empty());
    assert_eq!(
        std::fs::read(slow_root.join("notes.txt")).unwrap(),
        b"hello"
    );
    assert_eq!(cx.read(|cx| workspace.read(cx).preparing_transfers), 0);
}

#[gpui::test]
fn closing_waits_while_a_plan_is_asking_a_collision_question(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (workspace, cx) = workspace(cx, dir.path());
    std::fs::write(dir.path().join("source/notes.txt"), b"new").unwrap();
    std::fs::write(dir.path().join("dest/notes.txt"), b"old").unwrap();
    let (item, dest) = cx.read(|cx| {
        let session = workspace.read(cx).model.read(cx).session.clone();
        let item = Item {
            binding: Some(session.app().bind("source").unwrap()),
            ..source("notes.txt")
        };
        let dest = Location::vault_root("dest").with_binding(session.app().bind("dest").unwrap());
        (item, dest)
    });

    cx.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.operate(
                Operation::Plan {
                    kind: Kind::Copy,
                    sources: vec![Source::Vault(item)],
                    dest: Dest::Vault(dest),
                    cut: None,
                },
                window,
                cx,
            );
        });
    });
    wait_for(cx, |cx| {
        cx.update(|window, cx| window.has_active_dialog(cx))
    });
    assert_eq!(cx.read(|cx| workspace.read(cx).preparing_transfers), 1);
    assert!(cx.read(|cx| workspace.read(cx).model.read(cx).jobs.is_idle()));

    cx.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            assert!(!this.request_close(window, cx));
        });
    });
    window_stays_open_for(
        cx,
        Duration::from_millis(100),
        "the window stays open while the collision question waits",
    );

    cx.simulate_keystrokes("escape");
    wait_for(cx, |cx| cx.windows().is_empty());
    assert_eq!(cx.read(|cx| workspace.read(cx).preparing_transfers), 0);
    assert_eq!(
        std::fs::read(dir.path().join("dest/notes.txt")).unwrap(),
        b"old"
    );
}

#[gpui::test]
fn a_second_close_while_saving_exits_at_once(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let slow_root = dir.path().join("slow");
    std::fs::create_dir(&slow_root).unwrap();
    let local = dir.path().join("notes.txt");
    std::fs::write(&local, b"data").unwrap();
    let slow = slow_vault("slow", &slow_root, SlowBlock::Send);
    let session = session_with(dir.path(), vec![slow.vault]);
    let dest = bound_root(&session, "slow");
    let (workspace, cx) = open_workspace(cx, dir.path(), session);
    let step = upload_step(local, &dest, "notes.txt");
    cx.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.enqueue("Uploading 1 item".into(), vec![step], None, window, cx);
        });
    });
    wait_for(cx, |_| slow.started.available_permits() > 0);

    cx.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            assert!(!this.request_close(window, cx));
            assert_eq!(this.closing, Closing::Saving);
            assert!(
                this.request_close(window, cx),
                "a second close during Saving exits at once"
            );
            assert_eq!(this.closing, Closing::Saving);
        });
    });
    assert_eq!(
        cx.windows().len(),
        1,
        "the test harness doesn't remove it itself"
    );

    slow.release.notify_one();
    wait_for(cx, |_| {
        std::fs::read(slow_root.join("notes.txt")).unwrap_or_default() == b"data"
    });
}

#[gpui::test]
fn a_job_enqueued_during_the_save_keeps_the_window_open(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let gate_root = dir.path().join("gate");
    let slow_root = dir.path().join("slow");
    std::fs::create_dir(&gate_root).unwrap();
    std::fs::create_dir(&slow_root).unwrap();
    let local = dir.path().join("notes.txt");
    std::fs::write(&local, b"data").unwrap();
    let gate = slow_vault("gate", &gate_root, SlowBlock::List);
    let slow = slow_vault("slow", &slow_root, SlowBlock::Send);
    let session = session_with(dir.path(), vec![gate.vault, slow.vault]);
    let nav = session.clone();
    let dest = bound_root(&session, "slow");
    let (workspace, cx) = open_workspace(cx, dir.path(), session);
    cx.update(|_, cx| {
        crate::runtime::spawn(cx, async move {
            let _ = nav.goto(Location::vault_root("gate")).await;
        });
    });
    wait_for(cx, |_| gate.started.available_permits() > 0);

    let step = upload_step(local, &dest, "notes.txt");
    cx.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            // Both in one update, so the close always starts with an idle queue and can't
            // finish before the job is in it.
            this.closing = Closing::Saving;
            this.save_before_close(Duration::from_millis(200), window, cx);
            this.enqueue("Uploading 1 item".into(), vec![step], None, window, cx);
        });
    });
    wait_for(cx, |_| slow.started.available_permits() > 0);
    gate.release.notify_one();
    wait_for(cx, |cx| {
        cx.read(|cx| workspace.read(cx).closing == Closing::SaveFailed)
    });
    assert_eq!(
        cx.windows().len(),
        1,
        "a job queued during the save keeps the window open"
    );
    cx.read(|cx| {
        let model = workspace.read(cx).model.read(cx);
        assert!(!model.jobs.is_idle());
        assert!(model.activity.newest_first().any(|entry| {
            entry.summary
                == "Some file actions haven't finished. Let them finish before closing; \
                    closing again stops them."
        }));
    });

    slow.release.notify_one();
    wait_for(cx, |cx| {
        cx.read(|cx| workspace.read(cx).model.read(cx).jobs.is_idle())
    });
    assert_eq!(cx.windows().len(), 1, "the failed close stays open");
    assert_eq!(std::fs::read(slow_root.join("notes.txt")).unwrap(), b"data");
}

#[gpui::test]
fn a_keep_both_upload_finishing_while_closing_checks_the_later_edit(cx: &mut TestAppContext) {
    use crate::editing::Check;

    let KeepBothCase {
        _dir,
        workspace,
        cx,
        started,
        release,
        root: slow_root,
        local,
        dest,
        file,
        id,
    } = slow_keep_both_case(cx, SlowBlock::Send);
    let step = Step {
        op: Op::KeepEdit {
            local: local.clone(),
            dest,
        },
        name: "notes (2).txt".into(),
        force: false,
    };
    cx.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.editing.add(file.clone());
            this.editing
                .apply(id, &Check::ChangedMeanwhile { seen: file.seen });
            let job = this
                .enqueue(
                    "Saving your copy as “notes (2).txt”".into(),
                    vec![step],
                    None,
                    window,
                    cx,
                )
                .unwrap();
            this.editing.copying(id, job);
        });
    });
    wait_for(cx, |_| started.available_permits() > 0);
    let _first = started.try_acquire().unwrap();
    // The edit lands after the upload snapshot, before the upload finishes.
    std::fs::write(&local, b"edited after the upload snapshot").unwrap();

    cx.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            assert!(!this.request_close(window, cx));
        });
    });
    release.notify_one();

    wait_for(cx, |_| started.available_permits() > 0);
    assert_eq!(
        cx.windows().len(),
        1,
        "the window stays open while the later edit is checked"
    );
    release.notify_one();
    wait_for(cx, |cx| cx.windows().is_empty());
    assert_eq!(
        std::fs::read(slow_root.join("notes.txt")).unwrap(),
        b"their contents"
    );
    assert_eq!(
        std::fs::read(slow_root.join("notes (2).txt")).unwrap(),
        b"edited after the upload snapshot"
    );
}

#[gpui::test]
fn a_watched_edit_made_during_the_queue_wait_is_written_back_before_closing(
    cx: &mut TestAppContext,
) {
    use nimbus_vault::object::{Metadata, Object, ObjectId};

    let dir = tempfile::tempdir().unwrap();
    let open_root = dir.path().join("open");
    let slow_root = dir.path().join("slow");
    std::fs::create_dir(&open_root).unwrap();
    std::fs::create_dir(&slow_root).unwrap();
    let vault_file = open_root.join("notes.txt");
    std::fs::write(&vault_file, b"original").unwrap();
    let original = std::fs::metadata(&vault_file).unwrap();
    let local = dir.path().join("notes-copy.txt");
    std::fs::write(&local, b"original").unwrap();
    let upload = dir.path().join("upload.txt");
    std::fs::write(&upload, b"queued").unwrap();
    let slow = slow_vault("slow", &slow_root, SlowBlock::Send);
    let session = session_with(dir.path(), vec![fs_vault("open", &open_root), slow.vault]);
    let dest = bound_root(&session, "slow");
    let id = 1;
    let mut file = crate::support::opened_at(id, &local);
    file.item = Item {
        vault: "open".into(),
        binding: Some(session.app().bind("open").unwrap()),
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
    file.seen = crate::editing::Seen {
        modified: std::fs::metadata(&local).unwrap().modified().ok(),
        len: b"original".len() as u64,
        hash: 0,
    };
    let (workspace, cx) = open_workspace(cx, dir.path(), session);
    let step = upload_step(upload, &dest, "upload.txt");
    cx.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.editing.add(file.clone());
            this.enqueue("Uploading 1 item".into(), vec![step], None, window, cx);
        });
    });
    wait_for(cx, |_| slow.started.available_permits() > 0);
    cx.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            assert!(!this.request_close(window, cx));
        });
    });
    // Let the first close check find the copy unchanged before editing it during the wait.
    window_stays_open_for(
        cx,
        Duration::from_millis(100),
        "the window stays open while closing waits for the queue",
    );
    std::fs::write(&local, b"second edit during the queue wait").unwrap();
    slow.release.notify_one();

    wait_for(cx, |cx| cx.windows().is_empty());
    assert_eq!(
        std::fs::read(&vault_file).unwrap(),
        b"second edit during the queue wait"
    );
}

#[gpui::test]
fn a_keep_both_plan_counts_as_pending_work_while_closing(cx: &mut TestAppContext) {
    use crate::dialog::EditChoice;
    use crate::editing::Check;

    let KeepBothCase {
        _dir,
        workspace,
        cx,
        started,
        release,
        root: slow_root,
        local: _,
        dest: _,
        file,
        id,
    } = slow_keep_both_case(cx, SlowBlock::List);
    cx.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.editing.add(file.clone());
            this.editing
                .apply(id, &Check::ChangedMeanwhile { seen: file.seen });
            this.resolve_edit(id, EditChoice::KeepBoth, window, cx);
            assert_eq!(this.preparing_transfers, 1);
        });
    });
    wait_for(cx, |_| started.available_permits() > 0);
    assert_eq!(cx.read(|cx| workspace.read(cx).preparing_transfers), 1);
    assert!(cx.read(|cx| workspace.read(cx).model.read(cx).jobs.is_idle()));

    cx.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            assert!(!this.request_close(window, cx));
        });
    });
    window_stays_open_for(
        cx,
        Duration::from_millis(100),
        "the window stays open while the Keep Both plan is preparing",
    );

    release.notify_one();
    wait_for(cx, |cx| cx.windows().is_empty());
    assert_eq!(cx.read(|cx| workspace.read(cx).preparing_transfers), 0);
    assert_eq!(
        std::fs::read(slow_root.join("notes.txt")).unwrap(),
        b"their contents"
    );
    assert_eq!(
        std::fs::read(slow_root.join("notes (2).txt")).unwrap(),
        b"first edit"
    );
}

#[gpui::test]
fn a_failed_keep_both_plan_stops_counting_as_pending_work(cx: &mut TestAppContext) {
    use crate::dialog::EditChoice;
    use crate::editing::Check;

    let dir = tempfile::tempdir().unwrap();
    let (workspace, cx) = workspace(cx, dir.path());
    let local = dir.path().join("local-notes.txt");
    std::fs::write(&local, b"my edit").unwrap();
    let id = 1;
    let mut file = crate::support::opened_at(id, &local);
    file.item.binding = None;
    cx.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.editing.add(file.clone());
            this.editing
                .apply(id, &Check::ChangedMeanwhile { seen: file.seen });
            this.resolve_edit(id, EditChoice::KeepBoth, window, cx);
            assert_eq!(this.preparing_transfers, 1);
        });
    });
    wait_for(cx, |cx| {
        cx.read(|cx| {
            let this = workspace.read(cx);
            this.preparing_transfers == 0 && this.editing.get(id).is_none()
        })
    });
    assert!(cx.read(|cx| workspace.read(cx).model.read(cx).jobs.is_idle()));
    cx.read(|cx| {
        let left = workspace.read(cx).editing.left_behind();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].path, local);
    });
}

#[gpui::test]
fn new_work_after_a_failed_close_clears_it(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (workspace, cx) = workspace(cx, dir.path());
    let dest = cx.read(|cx| {
        let session = workspace.read(cx).model.read(cx).session.clone();
        bound_root(&session, "dest")
    });
    cx.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.closing = Closing::SaveFailed;
            let step = Step {
                op: Op::NewFolder { dest },
                name: "created".into(),
                force: false,
            };
            this.enqueue("Creating 1 folder".into(), vec![step], None, window, cx);
            assert_eq!(this.closing, Closing::No, "new work clears a failed close");
        });
    });
    wait_for(cx, |cx| {
        cx.read(|cx| workspace.read(cx).model.read(cx).jobs.is_idle())
    });
    assert!(dir.path().join("dest/created").is_dir());
}

#[gpui::test]
fn forgetting_a_vault_retires_its_clipboard_items_and_preserves_editor_copies(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (workspace, cx) = workspace(cx, dir.path());
    let copy = dir.path().join("unsaved.txt");
    std::fs::write(&copy, "keep my version").unwrap();

    cx.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            let mut opened = crate::support::opened_at(1, &copy);
            opened.item = source("notes.txt");
            workspace.editing.add(opened);
            workspace.model.update(cx, |model, _| {
                model.set_clipboard(Clipboard {
                    items: vec![
                        source("notes.txt"),
                        Item {
                            vault: "dest".into(),
                            ..source("unrelated.txt")
                        },
                    ],
                    cut: true,
                });
            });
            workspace.forget_confirmed("source".into(), window, cx);
        });
    });
    wait_for(cx, |cx| {
        cx.read(|cx| {
            workspace
                .read(cx)
                .model
                .read(cx)
                .forgotten_version("source")
                == 1
        })
    });
    cx.read(|cx| {
        let workspace = workspace.read(cx);
        let (_, clipboard) = workspace.model.read(cx).clipboard().unwrap();
        assert_eq!(clipboard.items.len(), 1);
        assert_eq!(clipboard.items[0].vault, "dest");
        assert!(workspace.editing.get(1).is_none());
        assert_eq!(workspace.editing.left_behind()[0].path, copy);
    });
    assert_eq!(std::fs::read_to_string(copy).unwrap(), "keep my version");
}

#[gpui::test]
fn reloading_a_vault_retires_its_clipboard_and_edits_and_reloads_its_tab(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (workspace, cx) = workspace(cx, dir.path());
    let model = cx.read(|cx| workspace.read(cx).model.clone());
    let session = cx.read(|cx| model.read(cx).session.clone());
    std::fs::write(dir.path().join("source/notes"), b"original").unwrap();
    let old_binding = session.app().bind("source").unwrap();
    let copy = dir.path().join("unsaved-notes.txt");
    std::fs::write(&copy, b"my edit").unwrap();

    cx.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let browsers = this.browsers(cx);
            panels::navigate(
                browsers[0].as_ref(),
                Location::vault_root("source"),
                window,
                cx,
            );
        });
    });
    wait_for(cx, |cx| {
        cx.read(|cx| {
            model.read(cx).focused_location(cx).is_some_and(|location| {
                location.vault.as_deref() == Some("source") && location.binding.is_some()
            })
        })
    });

    cx.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            let mut item = source("notes");
            item.binding = Some(old_binding.clone());
            let mut opened = crate::support::opened_at(1, &copy);
            opened.item = item.clone();
            this.editing.add(opened);
            this.model.update(cx, |model, cx| {
                model.set_clipboard(Clipboard {
                    items: vec![item],
                    cut: true,
                });
                model.sync.start("source");
                cx.notify();
            });
        });
    });

    let replacement = dir.path().join("source-replacement");
    std::fs::create_dir(&replacement).unwrap();
    std::fs::write(replacement.join("notes"), b"replacement").unwrap();
    crate::support::reload_vault_config(&dir.path().join("source.toml"), "source", &replacement);
    let change_slot = std::sync::Arc::new(std::sync::Mutex::new(None));
    let slot = change_slot.clone();
    let dir_path = dir.path().to_path_buf();
    cx.update(|_, cx| {
        crate::runtime::spawn(cx, async move {
            let change = session
                .clone()
                .add_vault(dir_path.join("source.toml"))
                .await;
            *slot.lock().unwrap() = Some(change);
        });
    });
    wait_for(cx, |_| change_slot.lock().unwrap().is_some());
    let change = change_slot.lock().unwrap().take().unwrap();
    assert_eq!(change.replaced.as_deref(), Some("source"));

    cx.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.finish_added_vault(Ok(change), window, cx);
        });
    });
    wait_for(cx, |cx| {
        cx.read(|cx| {
            model.read(cx).focused_location(cx).is_some_and(|location| {
                location.vault.as_deref() == Some("source")
                    && location.binding.as_ref() != Some(&old_binding)
            })
        })
    });
    cx.read(|cx| {
        let this = workspace.read(cx);
        let model = this.model.read(cx);
        assert_eq!(model.forgotten_version("source"), 1);
        assert!(model.clipboard().is_none());
        assert!(!model.sync.is_busy("source"));
        assert!(model.sync.outcome("source").is_none());
        assert!(this.editing.is_empty());
        assert_eq!(this.editing.left_behind()[0].path, copy);
        let summaries: Vec<_> = model
            .activity
            .newest_first()
            .map(|entry| entry.summary.as_str())
            .collect();
        assert!(
            summaries.contains(
                &"Reloaded “source”. Cut or copied items and selections from before were cleared."
            ),
            "{summaries:?}"
        );
        let kept = format!("Your version is kept at {}.", copy.display());
        assert!(
            summaries.iter().any(|summary| *summary == kept),
            "{summaries:?}"
        );
        let focused = model.focused_location(cx).unwrap();
        assert_eq!(focused.vault.as_deref(), Some("source"));
        assert_ne!(focused.binding.as_ref(), Some(&old_binding));
    });
    assert_eq!(
        std::fs::read(dir.path().join("source/notes")).unwrap(),
        b"original"
    );
    assert_eq!(
        std::fs::read(replacement.join("notes")).unwrap(),
        b"replacement"
    );
    assert!(!dir.path().join("dest/notes").exists());
    assert_eq!(std::fs::read(&copy).unwrap(), b"my edit");
}

#[gpui::test]
fn a_stale_step_is_refused_and_recorded_in_plain_language(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (workspace, cx) = workspace(cx, dir.path());
    std::fs::write(dir.path().join("source/keep.txt"), b"original").unwrap();
    let model = cx.read(|cx| workspace.read(cx).model.clone());
    let session = cx.read(|cx| model.read(cx).session.clone());
    let binding = session.app().bind("source").unwrap();
    let step = Step {
        op: crate::transfer::Op::Delete {
            item: Item {
                vault: "source".into(),
                binding: Some(binding),
                path: "/keep.txt".into(),
                name: "keep.txt".into(),
                kind: EntryKind::File,
            },
        },
        name: "keep.txt".into(),
        force: false,
    };

    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = done.clone();
    let replacement_root = std::sync::Arc::new(std::sync::Mutex::new(None));
    let root_slot = replacement_root.clone();
    let dir_path = dir.path().to_path_buf();
    cx.update(|_, cx| {
        crate::runtime::spawn(cx, async move {
            let replacement = crate::support::replace_vault(&session, &dir_path, "source").await;
            std::fs::write(replacement.join("keep.txt"), b"replacement").unwrap();
            *root_slot.lock().unwrap() = Some(replacement);
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        });
    });
    wait_for(cx, |_| done.load(std::sync::atomic::Ordering::SeqCst));

    cx.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.enqueue("Deleting 1 item".into(), vec![step], None, window, cx);
        });
    });
    let summary = "Didn't change anything: “source” was removed or replaced.";
    wait_for(cx, |cx| {
        cx.read(|cx| {
            workspace
                .read(cx)
                .model
                .read(cx)
                .activity
                .newest_first()
                .any(|entry| entry.summary == summary)
        })
    });
    cx.read(|cx| {
        let entry = workspace
            .read(cx)
            .model
            .read(cx)
            .activity
            .newest_first()
            .find(|entry| entry.summary == summary)
            .unwrap();
        assert_eq!(entry.level, Level::Error);
    });
    assert_eq!(
        std::fs::read(dir.path().join("source/keep.txt")).unwrap(),
        b"original"
    );
    let replacement = replacement_root.lock().unwrap().clone().unwrap();
    assert_eq!(
        std::fs::read(replacement.join("keep.txt")).unwrap(),
        b"replacement"
    );
}
