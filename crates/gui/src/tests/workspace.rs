use super::*;
use crate::browser::Location;
use crate::support::{report, wait_for};
use gpui::TestAppContext;

fn setup(path: Option<PathBuf>, window: &mut Window, cx: &mut Context<Workspace>) -> Workspace {
    Workspace::new(
        Session::new(Default::default()),
        report(Location::home(), Vec::new()),
        path,
        window,
        cx,
    )
}

#[gpui::test]
fn a_split_tab_and_a_moved_panel_survive_a_restart(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(layout::FILE_NAME);
    let (shell, win) = cx.add_window_view(|window, cx| setup(Some(path.clone()), window, cx));
    win.run_until_parked();
    win.simulate_keystrokes("secondary-\\");
    win.run_until_parked();
    win.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            assert_eq!(shell.browsers(cx).len(), 2);
            let vaults = shell.reveal(Kind::Vaults, window, cx);
            shell.place(&vaults, DockPlacement::Right, window, cx);
            let state = shell.layout_file(cx);
            assert_eq!(state.dock.center.children.len(), 2);
            layout::write(&path, &state).unwrap();
        })
    });
    let (restored, win) = cx.add_window_view(|window, cx| setup(Some(path), window, cx));
    win.run_until_parked();
    win.update(|window, cx| {
        restored.update(cx, |shell, cx| {
            assert_eq!(shell.browsers(cx).len(), 2);
            assert!(
                shell
                    .members(cx)
                    .iter()
                    .any(|(region, p)| *region == DockPlacement::Right
                        && p.panel_name(cx) == Kind::Vaults.name())
            );
            let panel = shell.reveal(Kind::Details, window, cx);
            shell.close_panel(panel.panel_id(cx), window, cx);
        })
    });
    win.simulate_keystrokes("alt-3");
    win.run_until_parked();
    assert!(win.read(|cx| {
        restored
            .read(cx)
            .members(cx)
            .iter()
            .any(|(_, p)| p.panel_name(cx) == Kind::Details.name())
    }));
}

#[gpui::test]
fn an_unusable_layout_opens_the_default_panels_and_records_a_notice(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(layout::FILE_NAME);
    std::fs::write(&path, "broken").unwrap();
    let (workspace, cx) = cx.add_window_view(|w, cx| setup(Some(path), w, cx));
    cx.run_until_parked();
    cx.read(|cx| {
        let shell = workspace.read(cx);
        assert_eq!(shell.members(cx).len(), 5);
        assert!(
            shell
                .model
                .read(cx)
                .activity
                .newest_first()
                .any(|entry| entry.summary.contains("default layout"))
        );
    });
}

#[gpui::test]
fn a_selected_palette_survives_reset_and_restart(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(layout::FILE_NAME);
    let themes = dir.path().join("themes");
    std::fs::create_dir(&themes).unwrap();
    std::fs::write(
        themes.join("ocean.json"),
        r##"{"name":"Ocean","mode":"dark","colors":{"background":"#112233"}}"##,
    )
    .unwrap();
    let setup = |window: &mut Window, cx: &mut Context<Workspace>| {
        Workspace::with_themes(
            Session::new(Default::default()),
            report(Location::home(), Vec::new()),
            None,
            Some(path.clone()),
            themes.clone(),
            window,
            cx,
        )
    };
    let (workspace, win) = cx.add_window_view(setup);
    win.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.select_theme(ThemeChoice::Custom("Ocean".into()), window, cx);
            workspace.reset(window, cx);
            assert_eq!(
                gpui_component::Theme::global(cx).theme_name().as_ref(),
                "Ocean"
            );
            assert_eq!(
                workspace.layout_file(cx).theme,
                ThemeChoice::Custom("Ocean".into())
            );
        });
    });

    let (_, win) = cx.add_window_view(setup);
    win.read(|cx| {
        let theme = gpui_component::Theme::global(cx);
        assert_eq!(theme.theme_name().as_ref(), "Ocean");
        assert_eq!(theme.background, gpui::rgb(0x112233).into());
    });

    std::fs::write(themes.join("ocean.json"), "{broken").unwrap();
    let (workspace, win) = cx.add_window_view(setup);
    win.read(|cx| {
        let workspace = workspace.read(cx);
        assert_eq!(workspace.theme, ThemeChoice::System);
        assert_eq!(workspace.members(cx).len(), 5);
        assert!(
            workspace
                .model
                .read(cx)
                .activity
                .newest_first()
                .any(|entry| entry.summary.contains("theme is missing or invalid"))
        );
    });
}

#[gpui::test]
fn dark_and_system_restore_the_default_colors_after_a_named_palette(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
    let (workspace, win) = cx.add_window_view(|window, cx| setup(None, window, cx));
    win.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.select_theme(ThemeChoice::Nord, window, cx);
            assert_eq!(
                gpui_component::Theme::global(cx).theme_name().as_ref(),
                "Nord"
            );
            workspace.select_theme(ThemeChoice::Dark, window, cx);
            assert_eq!(
                gpui_component::Theme::global(cx).theme_name().as_ref(),
                "Default Dark"
            );
            let dark = gpui_component::Theme::global(cx);
            assert_eq!(dark.background, gpui::rgb(0x262e3b).into());
            assert_eq!(dark.sidebar, gpui::rgb(0x202733).into());
            assert_eq!(dark.primary, gpui::rgb(0x91bed0).into());
            workspace.select_theme(ThemeChoice::TokyoNight, window, cx);
            assert_eq!(
                gpui_component::Theme::global(cx).theme_name().as_ref(),
                "Tokyo Night"
            );
            workspace.select_theme(ThemeChoice::System, window, cx);
            assert_eq!(
                gpui_component::Theme::global(cx).mode,
                window.appearance().into(),
            );
            assert!(
                gpui_component::Theme::global(cx)
                    .theme_name()
                    .starts_with("Default")
            );
        });
    });
}

fn browser_locations(workspace: &Workspace, cx: &gpui::App) -> Vec<Location> {
    workspace
        .members(cx)
        .into_iter()
        .filter(|(_, panel)| panel.panel_name(cx) == Kind::Browser.name())
        .filter_map(|(_, panel)| match panel.dump(cx).info {
            gpui_component::dock::PanelInfo::Panel(value) => {
                layout::TabState::from_value(&value).map(|state| state.location())
            }
            _ => None,
        })
        .collect()
}

/// The saved layout has two browser tabs in dock order; the second is the saved focused one.
const TWO_BROWSER_LAYOUT: &str = r#"{"version":1,"theme":"dark","focused_browser":1,"dock":{"version":1,"center":{"panel_name":"StackPanel","children":[{"panel_name":"TabPanel","children":[{"panel_name":"BrowserTab","children":[],"info":{"panel":{"vault":"fs-vault","path":"/first","list":false,"show_hidden":false}}},{"panel_name":"BrowserTab","children":[],"info":{"panel":{"vault":"fs-vault","path":"/second","list":false,"show_hidden":false}}}],"info":{"tabs":{"active_index":1}}}],"info":{"stack":{"sizes":[100.0],"axis":0}}},"left_dock":{"panel":{"panel_name":"TabPanel","children":[{"panel_name":"VaultsPanel","children":[],"info":{"panel":null}}],"info":{"tabs":{"active_index":0}}},"placement":"left","size":220.0,"open":true}}}"#;

#[gpui::test]
fn a_startup_folder_moves_the_saved_focused_browser_not_the_first_tab(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::vault_session(dir.path(), &["fs-vault"]);
    for folder in ["first", "second", "startup"] {
        std::fs::create_dir(dir.path().join("fs-vault").join(folder)).unwrap();
    }
    let path = dir.path().join(layout::FILE_NAME);
    std::fs::write(&path, TWO_BROWSER_LAYOUT).unwrap();
    let first = crate::support::at("fs-vault", "/first");
    let startup = crate::support::at("fs-vault", "/startup");
    let (workspace, win) = cx.add_window_view(|window, cx| {
        Workspace::new_with_startup(
            session,
            report(startup.clone(), Vec::new()),
            Some(startup.clone()),
            Some(path.clone()),
            window,
            cx,
        )
    });
    crate::support::wait_for(win, |cx| {
        let workspace = workspace.read(cx);
        browser_locations(workspace, cx) == vec![first.clone(), startup.clone()]
    });
    win.read(|cx| {
        let workspace = workspace.read(cx);
        assert_eq!(
            browser_locations(workspace, cx),
            vec![first.clone(), startup.clone()]
        );
        assert_eq!(workspace.layout_file(cx).focused_browser, Some(1));
        assert_eq!(workspace.browsers(cx).len(), 2);
        assert!(
            workspace
                .members(cx)
                .iter()
                .any(|(_, panel)| panel.panel_name(cx) == Kind::Vaults.name())
        );
    });
}

#[gpui::test]
fn a_startup_folder_is_used_by_the_default_layout_without_a_saved_layout(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::vault_session(dir.path(), &["fs-vault"]);
    std::fs::create_dir(dir.path().join("fs-vault/startup")).unwrap();
    let startup = crate::support::at("fs-vault", "/startup");
    let path = dir.path().join(layout::FILE_NAME);
    let (workspace, win) = cx.add_window_view(|window, cx| {
        Workspace::new_with_startup(
            session,
            report(startup.clone(), Vec::new()),
            Some(startup.clone()),
            Some(path.clone()),
            window,
            cx,
        )
    });
    win.run_until_parked();
    win.read(|cx| {
        let workspace = workspace.read(cx);
        assert_eq!(browser_locations(workspace, cx), vec![startup.clone()]);
        assert_eq!(workspace.members(cx).len(), 5);
    });
}

#[gpui::test]
fn a_sync_that_finishes_after_forget_and_readd_does_not_touch_the_new_vault(
    cx: &mut TestAppContext,
) {
    use crate::session::SyncOutcome;
    use gpui_component::{Root, WindowExt as _};
    use nimbus_vault::vault::{SyncConflict, SyncReport};

    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::sync_session(dir.path());
    let bindings = session.bind_sync("backup").unwrap();
    let slot = std::rc::Rc::new(std::cell::RefCell::new(None));
    let slot_for_view = slot.clone();
    let (_view, win) = cx.add_window_view(move |window, cx| {
        let workspace = cx.new(|cx| {
            Workspace::new(
                session.clone(),
                report(Location::home(), Vec::new()),
                None,
                window,
                cx,
            )
        });
        *slot_for_view.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    let workspace = slot.borrow_mut().take().unwrap();
    win.run_until_parked();
    let model = win.read(|cx| workspace.read(cx).model.clone());
    let old_version = win.update(|_window, cx| {
        model.update(cx, |model, cx| {
            model.registry_changed(&crate::session::VaultChange {
                result: Ok("backup".into()),
                vaults: vec!["backup".into()],
                registered: Vec::new(),
                warnings: Vec::new(),
                replaced: None,
            });
            model.sync.start("backup");
            let version = model.forgotten_version("backup");
            model.forget_vault_items("backup");
            model.registry_changed(&crate::session::VaultChange {
                result: Ok("backup".into()),
                vaults: vec!["backup".into()],
                registered: Vec::new(),
                warnings: Vec::new(),
                replaced: None,
            });
            model.sync.start("backup");
            cx.notify();
            version
        })
    });

    win.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            let sync_report = SyncReport {
                copied: Vec::new(),
                unchanged: 0,
                conflicts: vec![SyncConflict {
                    id: "notes.txt".into(),
                    reason: "newer at the destination".into(),
                    can_force: true,
                }],
            };
            workspace.finish_sync(
                super::sync::SyncRun {
                    vault: "backup".into(),
                    direction: crate::sync::Direction::Push,
                    version: old_version,
                    bindings,
                },
                Ok(SyncOutcome {
                    report: sync_report,
                    snapshot: report(Location::home(), Vec::new()),
                }),
                window,
                cx,
            );
        });
        assert!(!window.has_active_dialog(cx));
    });
    win.read(|cx| {
        let model = model.read(cx);
        assert!(model.sync.is_busy("backup"));
        assert!(model.sync.outcome("backup").is_none());
        assert!(model.activity.is_empty());
    });
}

#[gpui::test]
fn cancelling_a_sync_conflict_closes_only_its_own_dialog(cx: &mut TestAppContext) {
    use crate::session::SyncOutcome;
    use gpui_component::{Root, WindowExt as _};
    use nimbus_vault::vault::{SyncConflict, SyncReport};

    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::sync_session(dir.path());
    let bindings = session.bind_sync("backup").unwrap();
    let slot = std::rc::Rc::new(std::cell::RefCell::new(None));
    let slot_for_view = slot.clone();
    let (_view, win) = cx.add_window_view(move |window, cx| {
        let workspace = cx.new(|cx| {
            Workspace::new(
                session.clone(),
                report(Location::home(), Vec::new()),
                None,
                window,
                cx,
            )
        });
        *slot_for_view.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    let workspace = slot.borrow_mut().take().unwrap();
    win.run_until_parked();
    let model = win.read(|cx| workspace.read(cx).model.clone());
    let version = win.update(|_window, cx| {
        model.update(cx, |model, cx| {
            model.registry_changed(&crate::session::VaultChange {
                result: Ok("backup".into()),
                vaults: vec!["backup".into()],
                registered: Vec::new(),
                warnings: Vec::new(),
                replaced: None,
            });
            cx.notify();
            model.forgotten_version("backup")
        })
    });
    win.update(|window, cx| {
        window.open_dialog(cx, |dialog, _, _| {
            dialog.title("Underlying dialog").child("Keep this open")
        });
        workspace.update(cx, |workspace, cx| {
            let sync_report = SyncReport {
                copied: Vec::new(),
                unchanged: 0,
                conflicts: vec![SyncConflict {
                    id: "notes.txt".into(),
                    reason: "newer at the destination".into(),
                    can_force: true,
                }],
            };
            workspace.finish_sync(
                super::sync::SyncRun {
                    vault: "backup".into(),
                    direction: crate::sync::Direction::Push,
                    version,
                    bindings,
                },
                Ok(SyncOutcome {
                    report: sync_report,
                    snapshot: report(Location::home(), Vec::new()),
                }),
                window,
                cx,
            );
        });
        assert!(window.has_active_dialog(cx));
    });
    win.run_until_parked();
    win.simulate_keystrokes("escape");
    win.run_until_parked();
    win.update(|window, cx| {
        assert!(
            window.has_active_dialog(cx),
            "the underlying dialog must stay open after cancelling the sync conflict"
        );
        window.close_all_dialogs(cx);
    });
}

#[gpui::test]
fn overwriting_after_a_conflict_refuses_a_replaced_peer(cx: &mut TestAppContext) {
    use crate::session::SyncOutcome;
    use gpui_component::{Root, WindowExt as _};
    use nimbus_vault::vault::{SyncConflict, SyncReport};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::sync_session(dir.path());
    std::fs::write(dir.path().join("LOCAL/a.txt"), b"local-data").unwrap();
    std::fs::write(dir.path().join("backup/a.txt"), b"old-peer").unwrap();
    let bindings = session.bind_sync("backup").unwrap();
    let slot = std::rc::Rc::new(std::cell::RefCell::new(None));
    let slot_for_view = slot.clone();
    let (_view, win) = cx.add_window_view(move |window, cx| {
        let workspace = cx.new(|cx| {
            Workspace::new(
                session.clone(),
                report(Location::home(), Vec::new()),
                None,
                window,
                cx,
            )
        });
        *slot_for_view.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    let workspace = slot.borrow_mut().take().unwrap();
    win.run_until_parked();
    let model = win.read(|cx| workspace.read(cx).model.clone());
    win.update(|window, cx| {
        model.update(cx, |model, cx| {
            model.registry_changed(&crate::session::VaultChange {
                result: Ok("backup".into()),
                vaults: vec!["LOCAL".into(), "backup".into()],
                registered: Vec::new(),
                warnings: Vec::new(),
                replaced: None,
            });
            cx.notify();
        });
        workspace.update(cx, |workspace, cx| {
            let sync_report = SyncReport {
                copied: Vec::new(),
                unchanged: 0,
                conflicts: vec![SyncConflict {
                    id: "a.txt".into(),
                    reason: "newer at the destination".into(),
                    can_force: true,
                }],
            };
            workspace.finish_sync(
                super::sync::SyncRun {
                    vault: "backup".into(),
                    direction: crate::sync::Direction::Push,
                    version: 0,
                    bindings: bindings.clone(),
                },
                Ok(SyncOutcome {
                    report: sync_report,
                    snapshot: report(Location::home(), Vec::new()),
                }),
                window,
                cx,
            );
        });
        assert!(window.has_active_dialog(cx));
    });

    // Replace the peer after the conflict report but before the user clicks Overwrite.
    let done = Arc::new(AtomicBool::new(false));
    let flag = done.clone();
    let replacement_root = Arc::new(Mutex::new(None));
    let root_slot = replacement_root.clone();
    let dir_path = dir.path().to_path_buf();
    let session_for_replace = win.read(|cx| model.read(cx).session.clone());
    win.update(|_, cx| {
        crate::runtime::spawn(cx, async move {
            let replacement =
                crate::support::replace_vault(&session_for_replace, &dir_path, "backup").await;
            std::fs::write(replacement.join("a.txt"), b"replacement").unwrap();
            *root_slot.lock().unwrap() = Some(replacement);
            flag.store(true, Ordering::SeqCst);
        });
    });
    crate::support::wait_for(win, |_| done.load(Ordering::SeqCst));

    win.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.overwrite_sync(
                super::sync::SyncRun {
                    vault: "backup".into(),
                    direction: crate::sync::Direction::Push,
                    version: 0,
                    bindings,
                },
                window,
                cx,
            );
        });
    });
    let summary = "Didn't change anything: “backup” was removed or replaced.";
    crate::support::wait_for(win, |cx| {
        model
            .read(cx)
            .activity
            .newest_first()
            .any(|entry| entry.summary == summary)
    });
    assert_eq!(
        std::fs::read(dir.path().join("LOCAL/a.txt")).unwrap(),
        b"local-data"
    );
    assert_eq!(
        std::fs::read(dir.path().join("backup/a.txt")).unwrap(),
        b"old-peer"
    );
    let replacement = replacement_root.lock().unwrap().clone().unwrap();
    assert_eq!(
        std::fs::read(replacement.join("a.txt")).unwrap(),
        b"replacement"
    );
}

struct SyncDocs<'a> {
    workspace: Entity<Workspace>,
    model: Entity<Model>,
    panel: Handle,
    win: &'a mut gpui::VisualTestContext,
    _dir: tempfile::TempDir,
    bindings: crate::session::SyncBindings,
    location: Location,
}

/// Opens a workspace window with one browser tab, reports `vaults` as registered with
/// `backup` and returns the workspace, its model, the browser panel and the window context.
fn workspace_with_browser<'a>(
    cx: &'a mut TestAppContext,
    session: Session,
    vaults: &[&str],
) -> (
    Entity<Workspace>,
    Entity<Model>,
    Handle,
    &'a mut gpui::VisualTestContext,
) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
    let (workspace, win) = cx.add_window_view(move |window, cx| {
        Workspace::new(
            session,
            report(Location::home(), Vec::new()),
            None,
            window,
            cx,
        )
    });
    win.run_until_parked();
    let (model, panel) = win.read(|cx| {
        let workspace = workspace.read(cx);
        (workspace.model.clone(), workspace.browsers(cx)[0].clone())
    });
    win.update(|_window, cx| {
        model.update(cx, |model, cx| {
            model.registry_changed(&crate::session::VaultChange {
                result: Ok("backup".into()),
                vaults: vaults.iter().map(|vault| (*vault).to_owned()).collect(),
                registered: Vec::new(),
                warnings: Vec::new(),
                replaced: None,
            });
            cx.notify();
        });
    });
    (workspace, model, panel, win)
}

/// Finishes `backup`'s push sync with `result`, as a run started before any vault was forgotten.
fn finish_backup_sync(
    workspace: &Entity<Workspace>,
    win: &mut gpui::VisualTestContext,
    bindings: crate::session::SyncBindings,
    result: Result<crate::session::SyncOutcome, crate::notice::Failure>,
) {
    win.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.finish_sync(
                super::sync::SyncRun {
                    vault: "backup".into(),
                    direction: crate::sync::Direction::Push,
                    version: 0,
                    bindings,
                },
                result,
                window,
                cx,
            );
        });
    });
}

/// Shows the workspace's Sync panel the way the View menu does, then draws it so its debug
/// selectors have bounds to click.
fn show_sync_panel(workspace: &Entity<Workspace>, win: &mut gpui::VisualTestContext) {
    win.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.reveal(Kind::Sync, window, cx);
        });
    });
    win.update(|window, cx| window.draw(cx).clear(cx));
}

/// Clicks the element with `selector`, leaking the formatted string because `debug_bounds`
/// wants a `'static` key.
fn click_selector(win: &mut gpui::VisualTestContext, selector: String) {
    let position = win
        .debug_bounds(selector.leak())
        .expect("the element should be drawn")
        .center();
    win.simulate_click(position, Default::default());
}

/// A workspace whose one browser tab really loaded `LOCAL:/docs` with `notes.txt` selected,
/// then had `docs` removed behind the GUI's back. The sync model knows `backup` and `LOCAL`
/// are registered, ready for `finish_sync`.
fn workspace_with_removed_selected_docs<'a>(cx: &'a mut TestAppContext) -> SyncDocs<'a> {
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::sync_session(dir.path());
    std::fs::create_dir_all(dir.path().join("LOCAL/docs")).unwrap();
    std::fs::write(dir.path().join("LOCAL/docs/notes.txt"), b"notes").unwrap();
    let bindings = session.bind_sync("backup").unwrap();
    let (workspace, model, panel, win) = workspace_with_browser(cx, session, &["LOCAL", "backup"]);
    let docs = Location::vault_root("LOCAL").child("docs");
    win.update(|window, cx| panels::navigate(panel.as_ref(), docs.clone(), window, cx));
    wait_for(win, |cx| {
        panels::browser_view(panel.as_ref(), cx)
            .is_some_and(|view| view.pending.is_none() && view.entries == ["notes.txt"])
    });
    win.update(|window, cx| window.draw(cx).clear(cx));
    let position = win
        .debug_bounds("nimbus-entry-notes.txt")
        .expect("the local docs file should be drawn")
        .center();
    win.simulate_click(position, Default::default());
    wait_for(win, |cx| {
        panels::browser_view(panel.as_ref(), cx).is_some_and(|view| {
            view.selection == ["notes.txt"] && view.anchor.as_deref() == Some("notes.txt")
        })
    });
    let location = win.read(|cx| {
        panels::browser_view(panel.as_ref(), cx)
            .expect("the browser tab exists")
            .location
    });
    std::fs::remove_dir_all(dir.path().join("LOCAL/docs")).unwrap();
    SyncDocs {
        workspace,
        model,
        panel,
        win,
        _dir: dir,
        bindings,
        location,
    }
}

fn assert_reload_cleared_removed_docs(fixture: &SyncDocs<'_>) {
    wait_for(fixture.win, |cx| {
        panels::browser_view(fixture.panel.as_ref(), cx)
            .is_some_and(|view| view.pending.is_none() && view.listing_error.is_some())
    });
    fixture.win.read(|cx| {
        let view =
            panels::browser_view(fixture.panel.as_ref(), cx).expect("the browser tab exists");
        assert_eq!(view.location, fixture.location);
        assert!(view.entries.is_empty());
        assert!(view.selection.is_empty());
        assert_eq!(view.selected_items, 0);
        assert!(view.anchor.is_none());
        assert!(view.listing_error.is_some());
    });
}

#[gpui::test]
fn a_successful_sync_reload_clears_the_listing_when_the_shown_folder_was_removed(
    cx: &mut TestAppContext,
) {
    use crate::session::SyncOutcome;
    use nimbus_vault::vault::SyncReport;

    let fixture = workspace_with_removed_selected_docs(cx);
    finish_backup_sync(
        &fixture.workspace,
        fixture.win,
        fixture.bindings.clone(),
        Ok(SyncOutcome {
            report: SyncReport::default(),
            snapshot: report(Location::home(), Vec::new()),
        }),
    );
    assert_reload_cleared_removed_docs(&fixture);
}

#[gpui::test]
fn a_failed_sync_reload_also_clears_the_listing_when_the_shown_folder_was_removed(
    cx: &mut TestAppContext,
) {
    use crate::notice::Failure;

    let fixture = workspace_with_removed_selected_docs(cx);
    finish_backup_sync(
        &fixture.workspace,
        fixture.win,
        fixture.bindings.clone(),
        Err(Failure::plain("The sync stopped unexpectedly.")),
    );
    assert_reload_cleared_removed_docs(&fixture);
    fixture.win.read(|cx| {
        assert!(
            fixture
                .model
                .read(cx)
                .activity
                .newest_first()
                .any(|entry| entry.summary == "The sync stopped unexpectedly.")
        );
    });
}

#[gpui::test]
fn a_post_sync_reload_keeps_targeting_a_pending_navigation_to_another_folder(
    cx: &mut TestAppContext,
) {
    use crate::session::SyncOutcome;
    use crate::support::{SlowBlock, SlowVault, fs_vault, slow_vault};
    use nimbus_vault::vault::SyncReport;

    let dir = tempfile::tempdir().unwrap();
    let local_root = dir.path().join("LOCAL");
    let backup_root = dir.path().join("backup");
    let slow_root = dir.path().join("slow");
    for root in [&local_root, &backup_root, &slow_root] {
        std::fs::create_dir_all(root).unwrap();
    }
    std::fs::write(local_root.join("local.txt"), b"local").unwrap();
    let SlowVault {
        vault,
        started,
        release,
    } = slow_vault("slow", &slow_root, SlowBlock::List);
    let app = nimbus_core::app::App::with_vaults(
        dir.path().join("session.toml"),
        vec![
            fs_vault("LOCAL", &local_root),
            fs_vault("backup", &backup_root),
            vault,
        ],
    )
    .unwrap();
    let session = Session::new(app);
    let bindings = session.bind_sync("backup").unwrap();
    let (workspace, _model, panel, win) =
        workspace_with_browser(cx, session, &["LOCAL", "backup", "slow"]);
    let local = Location::vault_root("LOCAL");
    let target = Location::vault_root("slow");
    win.update(|window, cx| panels::navigate(panel.as_ref(), local.clone(), window, cx));
    wait_for(win, |cx| {
        panels::browser_view(panel.as_ref(), cx).is_some_and(|view| {
            view.pending.is_none()
                && view.location.same_place(&local)
                && view.entries == ["local.txt"]
        })
    });
    win.update(|window, cx| panels::navigate(panel.as_ref(), target.clone(), window, cx));
    wait_for(win, |_| started.available_permits() > 0);
    let opening = win.read(|cx| {
        let view = panels::browser_view(panel.as_ref(), cx).expect("the browser tab exists");
        assert_eq!(view.pending, Some(target.clone()));
        assert!(view.location.same_place(&local));
        view.generation
    });
    finish_backup_sync(
        &workspace,
        win,
        bindings,
        Ok(SyncOutcome {
            report: SyncReport::default(),
            snapshot: report(Location::home(), Vec::new()),
        }),
    );
    win.read(|cx| {
        let view = panels::browser_view(panel.as_ref(), cx).expect("the browser tab exists");
        assert_eq!(view.pending, Some(target.clone()));
        assert!(view.generation > opening, "the sync must reload the tab");
    });
    release.notify_one();
    wait_for(win, |cx| {
        panels::browser_view(panel.as_ref(), cx)
            .is_some_and(|view| view.pending.is_none() && view.location.same_place(&target))
    });
    win.read(|cx| {
        let view = panels::browser_view(panel.as_ref(), cx).expect("the browser tab exists");
        assert!(view.location.same_place(&target));
        assert!(view.listing_error.is_none());
    });
}

#[gpui::test]
fn push_from_a_non_first_sync_row_copies_local_files_to_that_peer(cx: &mut TestAppContext) {
    use crate::sync::Direction;

    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::sync_session_with_peers(dir.path(), &["backup", "photos"]);
    std::fs::write(dir.path().join("LOCAL/push.txt"), b"from-local").unwrap();
    let (workspace, model, _panel, win) =
        workspace_with_browser(cx, session, &["LOCAL", "backup", "photos"]);
    show_sync_panel(&workspace, win);
    // With one shared element id per button, gpui would share the rows' pending mouse-down
    // state: the first row would clear it on mouse-up before the clicked row saw it.
    click_selector(win, "nimbus-sync-push-photos".into());
    wait_for(win, |cx| model.read(cx).sync.outcome("photos").is_some());
    win.read(|cx| {
        assert_eq!(
            model.read(cx).sync.outcome("photos").unwrap().direction,
            Direction::Push
        );
    });
    assert_eq!(
        std::fs::read(dir.path().join("photos/push.txt")).unwrap(),
        b"from-local"
    );
    assert!(!dir.path().join("backup/push.txt").exists());
}

#[gpui::test]
fn pull_from_a_non_first_sync_row_copies_that_peers_files_to_local(cx: &mut TestAppContext) {
    use crate::sync::Direction;

    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::sync_session_with_peers(dir.path(), &["backup", "photos"]);
    std::fs::write(dir.path().join("photos/pull.txt"), b"from-photos").unwrap();
    std::fs::write(dir.path().join("backup/other.txt"), b"from-backup").unwrap();
    let (workspace, model, _panel, win) =
        workspace_with_browser(cx, session, &["LOCAL", "backup", "photos"]);
    show_sync_panel(&workspace, win);
    // Same shared-id bug as Push: the first row would swallow the mouse-up before this row's
    // Pull button could fire.
    click_selector(win, "nimbus-sync-pull-photos".into());
    wait_for(win, |cx| model.read(cx).sync.outcome("photos").is_some());
    win.read(|cx| {
        assert_eq!(
            model.read(cx).sync.outcome("photos").unwrap().direction,
            Direction::Pull
        );
    });
    assert_eq!(
        std::fs::read(dir.path().join("LOCAL/pull.txt")).unwrap(),
        b"from-photos"
    );
    assert!(!dir.path().join("LOCAL/other.txt").exists());
}

#[gpui::test]
fn a_sync_that_finishes_after_its_vault_was_forgotten_leaves_no_stale_state(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::sync_session(dir.path());
    let bindings = session.bind_sync("backup").unwrap();
    let (workspace, win) = cx.add_window_view(move |window, cx| {
        Workspace::new(
            session.clone(),
            report(Location::home(), Vec::new()),
            None,
            window,
            cx,
        )
    });
    win.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            let model = workspace.model.clone();
            model.update(cx, |model, cx| {
                model.sync.start("backup");
                model.registry_changed(&crate::session::VaultChange {
                    result: Ok("backup".into()),
                    vaults: vec!["LOCAL".into()],
                    registered: Vec::new(),
                    warnings: Vec::new(),
                    replaced: None,
                });
                cx.notify();
            });
            workspace.finish_sync(
                super::sync::SyncRun {
                    vault: "backup".into(),
                    direction: crate::sync::Direction::Push,
                    version: 0,
                    bindings,
                },
                Ok(crate::session::SyncOutcome {
                    report: Default::default(),
                    snapshot: report(Location::home(), Vec::new()),
                }),
                window,
                cx,
            );
            let model = model.read(cx);
            assert!(!model.sync.is_busy("backup"));
            assert!(model.sync.outcome("backup").is_none());
            assert!(model.activity.is_empty());
        });
    });
}
