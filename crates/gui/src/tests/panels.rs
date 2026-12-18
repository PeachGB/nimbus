//! Focus a real browser in a two-pane window and send its keys through gpui's dispatch tree.
//! Both tabs start on the same listing so any leaked selection or view setting shows up.
use super::*;
use crate::browser::{EntryKind, Item, Location, ViewMode};
use crate::support::{SlowBlock, SlowVault, at, entry, fs_vault, report, slow_vault, wait_for};
use crate::transfer::{Op, Operation, Step};
use gpui::{Context, Entity, Focusable, TestAppContext, Window, div, prelude::*};
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

struct Pair {
    first: Entity<BrowserTab>,
    second: Entity<BrowserTab>,
    model: Entity<Model>,
}

impl Render for Pair {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .child(div().min_w_0().flex_1().child(self.first.clone()))
            .child(div().min_w_0().flex_1().child(self.second.clone()))
    }
}

#[gpui::test]
fn browser_shortcuts_belong_to_the_focused_tab(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
    let (pair, cx) = cx.add_window_view(|window, cx| {
        let report = report(at("local", "/docs"), vec![entry("notes", EntryKind::File)]);
        let model = cx.new(|_| Model::new(Session::new(Default::default()), report));
        register(model.clone(), cx);
        Pair {
            first: BrowserTab::new(model.clone(), None, window, cx),
            second: BrowserTab::new(model.clone(), None, window, cx),
            model,
        }
    });
    let (first, second, model) = cx.read(|cx| {
        let pair = pair.read(cx);
        (pair.first.clone(), pair.second.clone(), pair.model.clone())
    });
    cx.update(|window, cx| first.read(cx).focus_handle(cx).focus(window, cx));
    cx.simulate_keystrokes("secondary-shift-l");
    cx.update(|window, cx| second.read(cx).focus_handle(cx).focus(window, cx));
    cx.simulate_keystrokes("secondary-h");
    cx.run_until_parked();
    cx.read(|cx| {
        assert_eq!(first.read(cx).browser.view_mode, ViewMode::List);
        assert!(!first.read(cx).browser.show_hidden);
        assert_eq!(second.read(cx).browser.view_mode, ViewMode::Grid);
        assert!(second.read(cx).browser.show_hidden);
        assert_eq!(
            model.read(cx).focused_id(cx),
            Some(second.entity_id().into())
        );
    });
}

#[gpui::test]
fn a_restored_tab_at_the_startup_place_reuses_the_startup_listing(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::vault_session(dir.path(), &["A"]);
    let binding = session.app().bind("A").unwrap();
    let startup = Location::vault_root("A").with_binding(binding.clone());
    let initial = report(startup.clone(), vec![entry("old.txt", EntryKind::File)]);
    let saved = crate::layout::TabState::new(&Location::vault_root("A"), ViewMode::Grid, false);
    let (view, win) = cx.add_window_view(|window, cx| {
        let model = cx.new(|_| Model::new(session.clone(), initial));
        Single {
            first: BrowserTab::new(model, Some(saved), window, cx),
        }
    });
    win.read(|cx| {
        let tab = view.read(cx).first.read(cx);
        assert!(
            tab.pending.is_none(),
            "reusing the startup listing must not start a second goto"
        );
        assert_eq!(tab.browser.location, startup);
        assert!(
            tab.browser.selected_items().is_empty(),
            "nothing is selected before the user selects it"
        );
        let item = tab
            .browser
            .item(tab.browser.entry("old.txt").unwrap())
            .unwrap();
        assert_eq!(item.binding, Some(binding));
        assert!(tab.browser.listing_error.is_none());
        let names: Vec<_> = tab
            .browser
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, ["old.txt"]);
    });
}

#[gpui::test]
fn startup_warnings_and_listing_failures_reach_the_activity_panel(cx: &mut TestAppContext) {
    let mut report = report(Location::home(), vec![]);
    report
        .warnings
        .push("WARNING: The server is offline.".into());
    report.snapshot.listing = Err(crate::support::failure("This folder couldn't be loaded."));
    let model = cx.new(|_| Model::new(Session::new(Default::default()), report));
    cx.read(|cx| {
        let activity = &model.read(cx).activity;
        assert_eq!(activity.unseen_errors(), 1);
        let summaries: Vec<_> = activity
            .newest_first()
            .map(|e| e.summary.as_str())
            .collect();
        assert_eq!(
            summaries,
            ["This folder couldn't be loaded.", "The server is offline."]
        );
    });
}

fn two_vaults(window: &mut Window, cx: &mut Context<Pair>) -> Pair {
    let source = at("source", "/docs");
    let destination = at("destination", "/");
    let files = vec![
        entry("alpha.txt", EntryKind::File),
        entry("beta.txt", EntryKind::File),
        entry("gamma.txt", EntryKind::File),
    ];
    let model = cx.new(|_| Model::new(Session::new(Default::default()), report(source, files)));
    register(model.clone(), cx);
    let first = BrowserTab::new(model.clone(), None, window, cx);
    // Seed the second tab from a separate listing without starting a vault lookup.
    model.update(cx, |model, _| {
        model.startup_location = destination;
        model.startup_listing = Some(Ok(vec![entry("receiving", EntryKind::Folder)]));
    });
    let second = BrowserTab::new(model.clone(), None, window, cx);
    Pair {
        first,
        second,
        model,
    }
}

#[gpui::test]
fn right_click_keeps_a_selected_group_and_selects_an_unselected_item(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
    let (pair, win) = cx.add_window_view(two_vaults);
    win.update(|window, cx| window.draw(cx).clear(cx));
    let alpha = win.debug_bounds("nimbus-entry-alpha.txt").unwrap().center();
    let beta = win.debug_bounds("nimbus-entry-beta.txt").unwrap().center();
    let gamma = win.debug_bounds("nimbus-entry-gamma.txt").unwrap().center();
    win.simulate_click(alpha, Default::default());
    win.simulate_click(
        beta,
        gpui::Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    win.simulate_mouse_down(beta, gpui::MouseButton::Right, Default::default());
    win.simulate_mouse_up(beta, gpui::MouseButton::Right, Default::default());
    win.run_until_parked();
    win.read(|cx| {
        let selection = &pair.read(cx).first.read(cx).browser.selection;
        assert_eq!(
            selection.iter().map(String::as_str).collect::<Vec<_>>(),
            ["alpha.txt", "beta.txt"]
        );
    });
    win.simulate_keystrokes("escape");
    win.simulate_mouse_down(gamma, gpui::MouseButton::Right, Default::default());
    win.simulate_mouse_up(gamma, gpui::MouseButton::Right, Default::default());
    win.run_until_parked();
    win.read(|cx| {
        let selection = &pair.read(cx).first.read(cx).browser.selection;
        assert_eq!(
            selection.iter().map(String::as_str).collect::<Vec<_>>(),
            ["gamma.txt"]
        );
    });
}

#[gpui::test]
fn paste_shortcut_uses_the_focused_tab_and_keeps_copied_items_available(cx: &mut TestAppContext) {
    use crate::transfer::{Dest, Kind as TransferKind, Source};

    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
    let (pair, win) = cx.add_window_view(two_vaults);
    let (first, second, model) = win.read(|cx| {
        let pair = pair.read(cx);
        (pair.first.clone(), pair.second.clone(), pair.model.clone())
    });
    let operations = capture_operations(&model, win);
    win.update(|window, cx| {
        first.update(cx, |tab, cx| {
            tab.browser.select_only("alpha.txt".into());
            cx.notify();
        });
        first.read(cx).focus_handle(cx).focus(window, cx);
    });
    win.simulate_keystrokes("secondary-c");
    win.update(|window, cx| second.read(cx).focus_handle(cx).focus(window, cx));
    win.simulate_keystrokes("secondary-v");
    win.simulate_keystrokes("secondary-v");
    let events = operations.borrow();
    assert_eq!(events.len(), 2);
    for operation in events.iter() {
        let Operation::Plan {
            kind: TransferKind::Copy,
            sources,
            dest: Dest::Vault(dest),
            cut: None,
        } = operation
        else {
            panic!("expected a clipboard copy");
        };
        assert_eq!(dest, &at("destination", "/"));
        let [Source::Vault(item)] = sources.as_slice() else {
            panic!("expected one file")
        };
        assert_eq!(item.vault, "source");
        assert_eq!(item.path, std::path::Path::new("/docs/alpha.txt"));
    }
}

fn capture_operations(
    model: &Entity<Model>,
    win: &mut gpui::VisualTestContext,
) -> Rc<RefCell<Vec<Operation>>> {
    let operations = Rc::new(RefCell::new(Vec::new()));
    let events = operations.clone();
    win.update(|_, cx| {
        cx.subscribe(model, move |_, event: &Operation, _| {
            events.borrow_mut().push(event.clone())
        })
        .detach();
    });
    operations
}

#[gpui::test]
fn an_os_drop_targets_the_folder_under_the_pointer_in_another_tab(cx: &mut TestAppContext) {
    use gpui::{ExternalPaths, FileDropEvent};
    use std::path::PathBuf;

    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
    let (pair, win) = cx.add_window_view(two_vaults);
    let model = win.read(|cx| pair.read(cx).model.clone());
    let operations = capture_operations(&model, win);
    win.update(|window, cx| window.draw(cx).clear(cx));
    let paths = [
        PathBuf::from("/tmp/picture.png"),
        PathBuf::from("/tmp/docs"),
    ];
    for (selector, expected) in [
        ("nimbus-entry-receiving", at("destination", "/receiving")),
        ("nimbus-entry-alpha.txt", at("source", "/docs")),
    ] {
        let position = win.debug_bounds(selector).unwrap().center();
        win.simulate_event(FileDropEvent::Entered {
            position,
            paths: ExternalPaths(paths.clone().into()),
        });
        win.simulate_event(FileDropEvent::Submit { position });
        win.run_until_parked();
        let Some(Operation::Upload {
            paths: uploaded,
            dest,
        }) = operations.borrow_mut().pop()
        else {
            panic!("expected an upload to the folder under the pointer");
        };
        assert_eq!(uploaded, paths);
        assert_eq!(dest, expected);
        assert!(operations.borrow().is_empty());
    }
}

struct Single {
    first: Entity<BrowserTab>,
}

impl Render for Single {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.first.clone())
    }
}

/// A real filesystem vault named `fs-vault` with `docs/notes.txt`, and a session that can
/// list it. Returns the vault root so a test can remove `docs` behind the GUI's back.
fn docs_session(dir: &std::path::Path) -> (Session, std::path::PathBuf) {
    let root = dir.join("fs-vault");
    std::fs::create_dir_all(root.join("docs")).unwrap();
    std::fs::write(root.join("docs/notes.txt"), b"notes").unwrap();
    let app = nimbus_core::app::App::with_vaults(
        dir.join("session.toml"),
        vec![fs_vault("fs-vault", &root)],
    )
    .unwrap();
    (Session::new(app), root)
}

/// One registered browser tab in a test window, with the panel actions bound.
fn one_tab(
    cx: &mut TestAppContext,
    session: Session,
    initial: crate::session::Report,
) -> (
    &mut gpui::VisualTestContext,
    Entity<Model>,
    Entity<BrowserTab>,
) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
    let (view, win) = cx.add_window_view(|window, cx| {
        let model = cx.new(|_| Model::new(session, initial));
        register(model.clone(), cx);
        ModelSingle {
            first: BrowserTab::new(model.clone(), None, window, cx),
            model,
        }
    });
    let (model, first) = win.read(|cx| {
        let view = view.read(cx);
        (view.model.clone(), view.first.clone())
    });
    (win, model, first)
}

/// Opens `location` through the real session, waits for `notes.txt` to appear, selects it
/// and returns the location the tab now shows.
fn open_and_select(
    win: &mut gpui::VisualTestContext,
    first: &Entity<BrowserTab>,
    location: &Location,
) -> Location {
    win.update(|window, cx| {
        first.update(cx, |tab, cx| tab.open(location.clone(), window, cx));
    });
    wait_for(win, |cx| {
        let tab = first.read(cx);
        tab.pending.is_none()
            && tab.browser.location.same_place(location)
            && tab
                .browser
                .entries
                .iter()
                .any(|entry| entry.name == "notes.txt")
    });
    win.update(|_window, cx| {
        first.update(cx, |tab, cx| {
            tab.browser.select_only("notes.txt".into());
            cx.notify();
        });
    });
    win.read(|cx| first.read(cx).browser.location.clone())
}

/// Checks a failed navigation kept the shown listing, its selection and no listing error.
fn assert_listing_kept(
    win: &gpui::VisualTestContext,
    first: &Entity<BrowserTab>,
    location: &Location,
) {
    win.read(|cx| {
        let tab = first.read(cx);
        assert_eq!(&tab.browser.location, location);
        assert!(tab.browser.listing_error.is_none());
        let names: Vec<_> = tab
            .browser
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, ["notes.txt"]);
        let selection: Vec<_> = tab.browser.selection.iter().map(String::as_str).collect();
        assert_eq!(selection, ["notes.txt"]);
        assert_eq!(tab.browser.anchor.as_deref(), Some("notes.txt"));
        assert_eq!(tab.browser.selected_items().len(), 1);
    });
}

/// A real `source` fs vault whose `docs` folder holds `source_files`, plus a `slow` vault whose
/// root list blocks until released. Opening `target` stays pending until the release.
struct PendingFailure {
    session: Session,
    started: std::sync::Arc<tokio::sync::Semaphore>,
    release: std::sync::Arc<tokio::sync::Notify>,
    source: Location,
    target: Location,
}

fn pending_fixture(
    dir: &std::path::Path,
    target: Location,
    source_files: &[&str],
) -> PendingFailure {
    let source_root = dir.join("source");
    let slow_root = dir.join("slow");
    std::fs::create_dir_all(source_root.join("docs")).unwrap();
    std::fs::create_dir_all(&slow_root).unwrap();
    for file in source_files {
        std::fs::write(source_root.join(file), b"data").unwrap();
    }
    let SlowVault {
        vault,
        started,
        release,
    } = slow_vault("slow", &slow_root, SlowBlock::List);
    let app = nimbus_core::app::App::with_vaults(
        dir.join("session.toml"),
        vec![fs_vault("source", &source_root), vault],
    )
    .unwrap();
    let session = Session::new(app);
    let source = at("source", "/docs").with_binding(session.app().bind("source").unwrap());
    PendingFailure {
        session,
        started,
        release,
        source,
        target,
    }
}

/// A real `source` fs vault with `docs/notes.txt` and a `slow` vault whose root list blocks
/// until released. Navigating to `slow:/missing` stays pending until the release, then fails.
fn pending_failure_fixture(dir: &std::path::Path) -> PendingFailure {
    pending_fixture(dir, at("slow", "/missing"), &["docs/notes.txt"])
}

/// Starts navigating to the fixture's target and waits until the slow vault blocks it.
fn start_pending_failure(
    win: &mut gpui::VisualTestContext,
    first: &Entity<BrowserTab>,
    fixture: &PendingFailure,
) {
    win.update(|window, cx| {
        first.update(cx, |tab, cx| tab.open(fixture.target.clone(), window, cx));
    });
    wait_for(win, |_| fixture.started.available_permits() > 0);
    win.read(|cx| {
        let tab = first.read(cx);
        assert_eq!(tab.pending, Some(fixture.target.clone()));
    });
}

/// Loads `source:/docs` through the real session, selects `notes.txt`, then starts navigating
/// to the fixture's target and holds there.
fn hold_pending_failure(
    win: &mut gpui::VisualTestContext,
    first: &Entity<BrowserTab>,
    fixture: &PendingFailure,
) {
    open_and_select(win, first, &fixture.source);
    start_pending_failure(win, first, fixture);
    win.read(|cx| {
        let tab = first.read(cx);
        assert!(tab.browser.location.same_place(&fixture.source));
    });
}

/// Removes the selected `notes.txt` from `source:/docs` on disk and adds `fresh.txt`.
fn change_source_folder(dir: &std::path::Path) {
    let docs = dir.join("source/docs");
    std::fs::remove_file(docs.join("notes.txt")).unwrap();
    std::fs::write(docs.join("fresh.txt"), b"fresh").unwrap();
}

/// Waits for the changed shown folder to be relisted after the pending navigation failed, then
/// checks that the deleted file's selection is gone and only `fresh.txt` is listed.
fn assert_relisted_without_deleted_selection(
    win: &gpui::VisualTestContext,
    first: &Entity<BrowserTab>,
    model: &Entity<Model>,
    fixture: &PendingFailure,
) {
    wait_for(win, |cx| {
        let tab = first.read(cx);
        tab.pending.is_none()
            && tab
                .browser
                .entries
                .iter()
                .any(|entry| entry.name == "fresh.txt")
    });
    win.read(|cx| {
        let tab = first.read(cx);
        assert_eq!(tab.browser.location, fixture.source);
        assert!(tab.browser.listing_error.is_none());
        let names: Vec<_> = tab
            .browser
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, ["fresh.txt"]);
        assert!(tab.browser.selection.is_empty());
        assert!(tab.browser.anchor.is_none());
        assert!(tab.browser.selected_items().is_empty());
        assert!(
            model
                .read(cx)
                .activity
                .newest_first()
                .any(|entry| entry.summary.contains("missing")),
            "the pending folder's failure should be recorded in activity"
        );
    });
}

/// Lets the held navigation finish and checks its failure kept the old listing and selection.
fn finish_pending_failure(
    win: &mut gpui::VisualTestContext,
    first: &Entity<BrowserTab>,
    model: &Entity<Model>,
    fixture: &PendingFailure,
) {
    fixture.release.notify_one();
    wait_for(win, |cx| {
        let tab = first.read(cx);
        tab.pending.is_none()
            && model
                .read(cx)
                .activity
                .newest_first()
                .any(|entry| entry.summary.contains("missing"))
    });
    assert_listing_kept(win, first, &fixture.source);
}

#[gpui::test]
fn a_failed_refresh_of_the_shown_folder_clears_the_listing_and_selection(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (session, root) = docs_session(dir.path());
    let docs = at("fs-vault", "/docs");
    let (win, _model, first) = one_tab(cx, session, report(Location::home(), Vec::new()));
    let location = open_and_select(win, &first, &docs);
    std::fs::remove_dir_all(root.join("docs")).unwrap();
    win.update(|window, cx| {
        first.read(cx).focus_handle(cx).focus(window, cx);
    });
    win.simulate_keystrokes("secondary-r");
    wait_for(win, |cx| {
        let tab = first.read(cx);
        tab.pending.is_none() && tab.browser.listing_error.is_some()
    });
    win.read(|cx| {
        let tab = first.read(cx);
        assert_eq!(tab.browser.location, location);
        assert!(tab.browser.entries.is_empty());
        assert!(tab.browser.selection.is_empty());
        assert!(tab.browser.anchor.is_none());
        assert!(tab.browser.selected_items().is_empty());
    });
}

#[gpui::test]
fn opening_a_missing_different_folder_keeps_the_shown_listing_and_records_the_failure(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (session, _root) = docs_session(dir.path());
    let docs = at("fs-vault", "/docs");
    let (win, model, first) = one_tab(cx, session, report(Location::home(), Vec::new()));
    let location = open_and_select(win, &first, &docs);
    let missing = Location::vault_root("fs-vault").child("missing");
    win.update(|window, cx| {
        first.update(cx, |tab, cx| tab.open(missing, window, cx));
    });
    wait_for(win, |cx| {
        let tab = first.read(cx);
        tab.pending.is_none()
            && model
                .read(cx)
                .activity
                .newest_first()
                .any(|entry| entry.summary.contains("missing"))
    });
    assert_listing_kept(win, &first, &location);
    win.read(|cx| {
        assert!(
            model
                .read(cx)
                .activity
                .newest_first()
                .any(|entry| entry.summary == "Couldn't open the folder “missing” in “fs-vault”."),
            "the failed folder should be recorded in activity"
        );
    });
}

/// Holds a pending failed navigation, runs `trigger` to reload or refresh during it, checks a
/// new load started and then verifies its failure kept the shown listing.
fn pending_failure_with_trigger(
    cx: &mut TestAppContext,
    trigger: impl FnOnce(&mut gpui::VisualTestContext, &PendingFailure, &Entity<BrowserTab>),
) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = pending_failure_fixture(dir.path());
    let (win, model, first) = one_tab(
        cx,
        fixture.session.clone(),
        report(Location::home(), Vec::new()),
    );
    hold_pending_failure(win, &first, &fixture);
    let generation = win.read(|cx| first.read(cx).generation);
    trigger(win, &fixture, &first);
    win.read(|cx| {
        let tab = first.read(cx);
        assert!(
            tab.generation > generation,
            "the trigger must start a new load"
        );
        assert_eq!(tab.pending, Some(fixture.target.clone()));
    });
    finish_pending_failure(win, &first, &model, &fixture);
}

#[gpui::test]
fn refresh_while_another_folder_is_pending_keeps_it_and_preserves_the_listing_on_failure(
    cx: &mut TestAppContext,
) {
    pending_failure_with_trigger(cx, |win, _fixture, first| {
        win.update(|window, cx| {
            first.read(cx).focus_handle(cx).focus(window, cx);
        });
        win.simulate_keystrokes("secondary-r");
    });
}

#[gpui::test]
fn reload_while_another_folder_is_pending_keeps_it_and_preserves_the_listing_on_failure(
    cx: &mut TestAppContext,
) {
    pending_failure_with_trigger(cx, |win, _fixture, first| {
        let panel = gpui_component::dock::panel_handle(first.clone());
        win.update(|_window, cx| reload(panel.as_ref(), cx));
    });
}

#[gpui::test]
fn refreshing_an_affected_tab_while_another_folder_is_pending_keeps_it_and_preserves_the_listing_on_failure(
    cx: &mut TestAppContext,
) {
    pending_failure_with_trigger(cx, |win, fixture, first| {
        let panel = gpui_component::dock::panel_handle(first.clone());
        win.update(|_window, cx| refresh_at(panel.as_ref(), &fixture.target, cx));
    });
}

#[gpui::test]
fn refreshing_a_changed_shown_folder_while_another_folder_is_pending_relists_it_after_the_failure(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = pending_failure_fixture(dir.path());
    let (win, model, first) = one_tab(
        cx,
        fixture.session.clone(),
        report(Location::home(), Vec::new()),
    );
    hold_pending_failure(win, &first, &fixture);
    let panel = gpui_component::dock::panel_handle(first.clone());
    change_source_folder(dir.path());
    let generation = win.read(|cx| first.read(cx).generation);
    let pending = win.read(|cx| first.read(cx).pending.clone());
    win.update(|_window, cx| refresh_at(panel.as_ref(), &fixture.source, cx));
    win.read(|cx| {
        let tab = first.read(cx);
        assert_eq!(
            tab.generation, generation,
            "refresh_at must not start a load for the shown folder"
        );
        assert_eq!(
            tab.pending, pending,
            "refresh_at must not supersede the pending navigation"
        );
    });
    fixture.release.notify_one();
    assert_relisted_without_deleted_selection(win, &first, &model, &fixture);
}

#[gpui::test]
fn reloading_a_changed_shown_folder_while_another_folder_is_pending_relists_it_after_the_failure(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = pending_failure_fixture(dir.path());
    let (win, model, first) = one_tab(
        cx,
        fixture.session.clone(),
        report(Location::home(), Vec::new()),
    );
    hold_pending_failure(win, &first, &fixture);
    let panel = gpui_component::dock::panel_handle(first.clone());
    change_source_folder(dir.path());
    let generation = win.read(|cx| first.read(cx).generation);
    win.update(|_window, cx| reload(panel.as_ref(), cx));
    win.read(|cx| {
        let tab = first.read(cx);
        assert!(
            tab.generation > generation,
            "reload still reloads the pending folder"
        );
        assert_eq!(tab.pending, Some(fixture.target.clone()));
    });
    fixture.release.notify_one();
    assert_relisted_without_deleted_selection(win, &first, &model, &fixture);
}

#[gpui::test]
fn a_deleted_shown_folder_while_another_folder_is_pending_shows_the_listing_error_after_the_failure(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = pending_failure_fixture(dir.path());
    let (win, model, first) = one_tab(
        cx,
        fixture.session.clone(),
        report(Location::home(), Vec::new()),
    );
    hold_pending_failure(win, &first, &fixture);
    let panel = gpui_component::dock::panel_handle(first.clone());
    std::fs::remove_dir_all(dir.path().join("source")).unwrap();
    win.update(|_window, cx| refresh_at(panel.as_ref(), &fixture.source, cx));
    fixture.release.notify_one();
    wait_for(win, |cx| {
        let tab = first.read(cx);
        tab.pending.is_none() && tab.browser.listing_error.is_some()
    });
    win.read(|cx| {
        let tab = first.read(cx);
        assert_eq!(tab.browser.location, fixture.source);
        assert!(tab.browser.entries.is_empty());
        assert!(tab.browser.selection.is_empty());
        assert!(tab.browser.anchor.is_none());
        assert!(tab.browser.selected_items().is_empty());
        assert!(
            model
                .read(cx)
                .activity
                .newest_first()
                .any(|entry| entry.summary.contains("missing")),
            "the pending folder's failure should be recorded in activity"
        );
    });
}

#[gpui::test]
fn a_successful_pending_navigation_does_not_relist_a_folder_marked_changed(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = pending_fixture(dir.path(), at("slow", "/"), &["docs/notes.txt"]);
    let (win, _model, first) = one_tab(
        cx,
        fixture.session.clone(),
        report(Location::home(), Vec::new()),
    );
    hold_pending_failure(win, &first, &fixture);
    let panel = gpui_component::dock::panel_handle(first.clone());
    win.update(|_window, cx| refresh_at(panel.as_ref(), &fixture.source, cx));
    let generation = win.read(|cx| first.read(cx).generation);
    fixture.release.notify_one();
    wait_for(win, |cx| {
        let tab = first.read(cx);
        tab.pending.is_none() && tab.browser.location.vault.as_deref() == Some("slow")
    });
    win.run_until_parked();
    win.read(|cx| {
        let tab = first.read(cx);
        assert_eq!(
            tab.generation, generation,
            "a successful navigation must not start a relist of the changed folder"
        );
        assert!(tab.pending.is_none());
        assert!(tab.browser.listing_error.is_none());
        assert_eq!(tab.browser.location.vault.as_deref(), Some("slow"));
    });
}

#[gpui::test]
fn a_home_listing_changed_while_a_vault_is_pending_is_relisted_when_the_vault_fails(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = pending_failure_fixture(dir.path());
    let (win, model, first) = one_tab(
        cx,
        fixture.session.clone(),
        report(Location::home(), vec![entry("stale", EntryKind::Vault)]),
    );
    start_pending_failure(win, &first, &fixture);
    let panel = gpui_component::dock::panel_handle(first.clone());
    let generation = win.read(|cx| first.read(cx).generation);
    win.update(|_window, cx| registry_changed(panel.as_ref(), None, cx));
    win.read(|cx| {
        let tab = first.read(cx);
        assert_eq!(
            tab.generation, generation,
            "registry_changed must not relist Home while a vault is pending"
        );
        assert_eq!(tab.pending, Some(fixture.target.clone()));
    });
    fixture.release.notify_one();
    wait_for(win, |cx| {
        let tab = first.read(cx);
        tab.pending.is_none()
            && !tab
                .browser
                .entries
                .iter()
                .any(|entry| entry.name == "stale")
    });
    win.read(|cx| {
        let tab = first.read(cx);
        assert_eq!(tab.browser.location, Location::home());
        assert!(tab.browser.listing_error.is_none());
        let names: Vec<_> = tab
            .browser
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert!(
            names.contains(&"source") && names.contains(&"slow"),
            "Home should be relisted with the registered vaults: {names:?}"
        );
        assert!(
            model
                .read(cx)
                .activity
                .newest_first()
                .any(|entry| entry.summary.contains("missing")),
            "the pending vault's failure should be recorded in activity"
        );
    });
}

#[gpui::test]
fn an_empty_changed_shown_folder_relists_instead_of_showing_the_pending_failure(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = pending_fixture(dir.path(), at("slow", "/missing"), &[]);
    let (win, model, first) = one_tab(
        cx,
        fixture.session.clone(),
        report(Location::home(), Vec::new()),
    );
    win.update(|window, cx| {
        first.update(cx, |tab, cx| tab.open(fixture.source.clone(), window, cx));
    });
    wait_for(win, |cx| {
        let tab = first.read(cx);
        tab.pending.is_none()
            && tab.browser.location.same_place(&fixture.source)
            && tab.browser.entries.is_empty()
            && tab.browser.listing_error.is_none()
    });
    start_pending_failure(win, &first, &fixture);
    let panel = gpui_component::dock::panel_handle(first.clone());
    std::fs::write(dir.path().join("source/docs/added.txt"), b"added").unwrap();
    win.update(|_window, cx| refresh_at(panel.as_ref(), &fixture.source, cx));
    fixture.release.notify_one();
    wait_for(win, |cx| {
        let tab = first.read(cx);
        tab.pending.is_none()
            && tab
                .browser
                .entries
                .iter()
                .any(|entry| entry.name == "added.txt")
    });
    win.read(|cx| {
        let tab = first.read(cx);
        assert_eq!(tab.browser.location, fixture.source);
        assert!(tab.browser.listing_error.is_none());
        let names: Vec<_> = tab
            .browser
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, ["added.txt"]);
        assert!(tab.browser.selection.is_empty());
        assert!(
            model
                .read(cx)
                .activity
                .newest_first()
                .any(|entry| entry.summary.contains("missing")),
            "the pending folder's failure should be recorded in activity"
        );
    });
}

#[gpui::test]
fn refreshing_while_a_navigation_is_pending_targets_the_pending_folder(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let source_root = dir.path().join("source");
    let slow_root = dir.path().join("slow");
    std::fs::create_dir(&source_root).unwrap();
    std::fs::create_dir(&slow_root).unwrap();
    let slow = slow_vault("slow", &slow_root, SlowBlock::List);
    let app = nimbus_core::app::App::with_vaults(
        dir.path().join("session.toml"),
        vec![fs_vault("source", &source_root), slow.vault],
    )
    .unwrap();
    let session = Session::new(app);
    let initial = report(
        Location::vault_root("source"),
        vec![entry("old.txt", EntryKind::File)],
    );
    let (view, win) = cx.add_window_view(|window, cx| {
        let model = cx.new(|_| Model::new(session.clone(), initial));
        Single {
            first: BrowserTab::new(model, None, window, cx),
        }
    });
    win.run_until_parked();
    let first = win.read(|cx| view.read(cx).first.clone());

    win.update(|window, cx| {
        first.update(cx, |tab, cx| {
            tab.open(Location::vault_root("slow"), window, cx);
        });
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while slow.started.available_permits() == 0 {
        win.run_until_parked();
        assert!(
            std::time::Instant::now() < deadline,
            "the pending navigation never reached the slow vault"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    win.read(|cx| {
        let tab = first.read(cx);
        assert_eq!(tab.pending, Some(Location::vault_root("slow")));
        assert_eq!(tab.browser.location.vault.as_deref(), Some("source"));
    });

    win.update(|window, cx| {
        first.read(cx).focus_handle(cx).focus(window, cx);
    });
    win.simulate_keystrokes("secondary-r");
    slow.release.notify_one();
    wait_for(win, |cx| {
        let tab = first.read(cx);
        tab.pending.is_none() && tab.browser.location.vault.as_deref() == Some("slow")
    });
    win.read(|cx| {
        let tab = first.read(cx);
        assert!(tab.browser.listing_error.is_none());
    });
}

#[gpui::test]
fn a_failed_restoring_refresh_clears_stale_entries_and_selection(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
    let location = at("fs-vault", "/docs");
    let initial = report(location.clone(), vec![entry("notes.txt", EntryKind::File)]);
    let (view, win) = cx.add_window_view(|window, cx| {
        let model = cx.new(|_| Model::new(Session::new(Default::default()), initial));
        Single {
            first: BrowserTab::new(model, None, window, cx),
        }
    });
    win.run_until_parked();
    let first = win.read(|cx| view.read(cx).first.clone());
    win.update(|_window, cx| {
        first.update(cx, |tab, cx| {
            tab.browser.select_only("notes.txt".into());
            tab.load(location.clone(), true, cx);
        });
    });
    wait_for(win, |cx| {
        let tab = first.read(cx);
        tab.pending.is_none() && tab.browser.listing_error.is_some()
    });
    win.read(|cx| {
        let tab = first.read(cx);
        assert!(tab.browser.entries.is_empty());
        assert!(tab.browser.selection.is_empty());
        assert!(tab.browser.anchor.is_none());
    });

    win.update(|_window, cx| {
        first.update(cx, |tab, cx| {
            tab.load(Location::home(), false, cx);
        });
    });
    wait_for(win, |cx| {
        let tab = first.read(cx);
        tab.pending.is_none() && tab.browser.location == Location::home()
    });
    win.read(|cx| {
        let tab = first.read(cx);
        assert!(tab.browser.listing_error.is_none());
    });
}

#[gpui::test]
fn a_join_error_while_restoring_clears_stale_entries_and_selection(cx: &mut TestAppContext) {
    use nimbus_vault::{
        VaultResult,
        error::VaultError,
        object::{Object, ObjectId},
        origin::{ByteStream, Origin},
        vault::Vault,
    };

    struct PanickingListOrigin;
    #[async_trait::async_trait]
    impl Origin for PanickingListOrigin {
        async fn fetch(&self, id: &ObjectId) -> VaultResult<ByteStream> {
            Err(VaultError::NotFound(id.to_string()))
        }
        async fn list(&self, _id: &ObjectId) -> VaultResult<Vec<Object>> {
            panic!("simulated listing panic")
        }
        async fn get(&self, id: &ObjectId) -> VaultResult<Object> {
            Err(VaultError::NotFound(id.to_string()))
        }
        async fn put(&self, object: &mut Object, _destination: &ObjectId) -> VaultResult<Object> {
            Ok(object.clone())
        }
        async fn send(&self, _object: &Object, _payload: ByteStream) -> VaultResult<()> {
            Ok(())
        }
        async fn delete(&self, _id: &ObjectId) -> VaultResult<()> {
            Ok(())
        }
    }

    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let session_path = dir.path().join("session.toml");
    let location = at("broken", "/");
    let initial = report(location.clone(), vec![entry("stale.txt", EntryKind::File)]);
    let (view, win) = cx.add_window_view(|window, cx| {
        let vault = Vault::from_parts(
            "broken".into(),
            std::sync::Arc::new(PanickingListOrigin),
            ObjectId::from(""),
        )
        .unwrap();
        let app = nimbus_core::app::App::with_vaults(session_path, [vault]).unwrap();
        let model = cx.new(|_| Model::new(Session::new(app), initial));
        Single {
            first: BrowserTab::new(model, None, window, cx),
        }
    });
    win.run_until_parked();
    let first = win.read(|cx| view.read(cx).first.clone());
    win.update(|_window, cx| {
        first.update(cx, |tab, cx| {
            tab.browser.select_only("stale.txt".into());
            tab.load(location.clone(), true, cx);
        });
    });
    wait_for(win, |cx| {
        let tab = first.read(cx);
        tab.pending.is_none() && tab.browser.listing_error.is_some()
    });
    win.read(|cx| {
        let tab = first.read(cx);
        assert!(tab.browser.entries.is_empty());
        assert!(tab.browser.selection.is_empty());
        assert!(tab.browser.anchor.is_none());
    });
}

#[gpui::test]
fn a_tab_navigates_and_lists_while_a_transfer_step_is_blocked(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let source_root = dir.path().join("source");
    let slow_root = dir.path().join("slow");
    std::fs::create_dir(&source_root).unwrap();
    std::fs::create_dir(&slow_root).unwrap();
    std::fs::write(source_root.join("notes.txt"), b"hello").unwrap();
    let slow = crate::support::slow_vault("slow", &slow_root, crate::support::SlowBlock::Send);
    let app = nimbus_core::app::App::with_vaults(
        dir.path().join("session.toml"),
        vec![crate::support::fs_vault("source", &source_root), slow.vault],
    )
    .unwrap();
    let session = Session::new(app);
    let source_binding = session.app().bind("source").unwrap();
    let slow_binding = session.app().bind("slow").unwrap();
    let initial = report(
        Location::vault_root("source"),
        vec![entry("notes.txt", EntryKind::File)],
    );
    let (pair, cx) = cx.add_window_view(|window, cx| {
        let model = cx.new(|_| Model::new(session.clone(), initial));
        Pair {
            first: BrowserTab::new(model.clone(), None, window, cx),
            second: BrowserTab::new(model.clone(), None, window, cx),
            model,
        }
    });
    let first = cx.read(|cx| pair.read(cx).first.clone());

    // Start a transfer into the slow vault and hold it inside that vault's write.
    let step = Step {
        op: Op::Copy {
            item: Item {
                vault: "source".to_string(),
                binding: Some(source_binding.clone()),
                path: std::path::PathBuf::from("/notes.txt"),
                name: "notes.txt".to_string(),
                kind: EntryKind::File,
            },
            dest: Location::vault_root("slow").with_binding(slow_binding.clone()),
        },
        name: "notes.txt".to_string(),
        force: false,
    };
    let (sender, _) = futures::channel::mpsc::unbounded();
    let batch = crate::session::ProgressBatch::new(sender);
    let _transfer = cx.update(|_, cx| crate::runtime::spawn(cx, session.clone().run(step, batch)));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while slow.started.available_permits() == 0 {
        cx.run_until_parked();
        assert!(
            std::time::Instant::now() < deadline,
            "the transfer never reached its blocked write"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }

    // Reopen/reload the tab while the transfer is in flight. The tab has to reach its
    // listing and show the folder's entries without waiting for the transfer's write gate.
    cx.update(|window, cx| {
        first.update(cx, |tab, cx| {
            tab.open(Location::vault_root("source"), window, cx);
        });
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        let done = cx.read(|cx| {
            let tab = first.read(cx);
            tab.pending.is_none()
                && tab.browser.location.vault.as_deref() == Some("source")
                && tab.browser.listing_error.is_none()
                && tab
                    .browser
                    .entries
                    .iter()
                    .any(|entry| entry.name == "notes.txt")
        });
        if done {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the tab didn't finish navigating while the transfer was blocked"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }

    slow.release.notify_one();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        if std::fs::read(slow_root.join("notes.txt")).is_ok_and(|bytes| bytes == b"hello") {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the released transfer didn't finish"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

struct ModelSingle {
    first: Entity<BrowserTab>,
    model: Entity<Model>,
}

impl Render for ModelSingle {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.first.clone())
    }
}

#[gpui::test]
fn a_tab_whose_vault_was_replaced_goes_home_and_binds_the_replacement_again(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::vault_session(dir.path(), &["A"]);
    std::fs::write(dir.path().join("A/old.txt"), b"original").unwrap();
    let (view, win) = cx.add_window_view(|window, cx| {
        let model = cx.new(|_| Model::new(session.clone(), report(Location::home(), Vec::new())));
        ModelSingle {
            first: BrowserTab::new(model.clone(), None, window, cx),
            model,
        }
    });
    win.run_until_parked();
    let first = win.read(|cx| view.read(cx).first.clone());

    win.update(|window, cx| {
        first.update(cx, |tab, cx| {
            tab.open(Location::vault_root("A"), window, cx);
        });
    });
    wait_for(win, |cx| {
        let tab = first.read(cx);
        tab.pending.is_none()
            && tab.browser.location.vault.as_deref() == Some("A")
            && tab
                .browser
                .entries
                .iter()
                .any(|entry| entry.name == "old.txt")
    });
    let bound = win.read(|cx| first.read(cx).browser.location.clone());
    assert!(bound.binding.is_some());

    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = done.clone();
    let model = win.read(|cx| view.read(cx).model.clone());
    let session = win.read(|cx| model.read(cx).session.clone());
    let dir_path = dir.path().to_path_buf();
    win.update(|_, cx| {
        crate::runtime::spawn(cx, async move {
            let replacement = crate::support::replace_vault(&session, &dir_path, "A").await;
            std::fs::write(replacement.join("new.txt"), b"replacement").unwrap();
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        });
    });
    wait_for(win, |_| done.load(std::sync::atomic::Ordering::SeqCst));

    // Refreshing the bound listing must not show the replacement under the old tab.
    win.update(|_window, cx| {
        first.update(cx, |tab, cx| {
            tab.load(tab.browser.location.clone(), false, cx);
        });
    });
    wait_for(win, |cx| {
        let tab = first.read(cx);
        tab.pending.is_none() && tab.browser.location == Location::home()
    });
    win.read(|cx| {
        let tab = first.read(cx);
        let model = view.read(cx).model.read(cx);
        assert!(
            tab.browser
                .entries
                .iter()
                .all(|entry| entry.name != "new.txt"),
            "replacement files must not appear under the old tab"
        );
        assert!(
            model.activity.newest_first().any(|entry| entry.summary
                == "This folder couldn't be loaded: “A” was removed or replaced.")
        );
    });

    // Navigating to the vault again names it fresh, so it binds the replacement.
    win.update(|window, cx| {
        first.update(cx, |tab, cx| {
            tab.open(Location::vault_root("A"), window, cx);
        });
    });
    wait_for(win, |cx| {
        let tab = first.read(cx);
        tab.pending.is_none()
            && tab
                .browser
                .entries
                .iter()
                .any(|entry| entry.name == "new.txt")
    });
    win.read(|cx| {
        let tab = first.read(cx);
        assert_eq!(tab.browser.location.vault.as_deref(), Some("A"));
        assert_ne!(tab.browser.location.binding, bound.binding);
    });
}

#[gpui::test]
fn a_replaced_registration_clears_the_selection_reloads_unbound_and_keeps_focus(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::vault_session(dir.path(), &["A", "B"]);
    std::fs::write(dir.path().join("A/notes"), b"original").unwrap();
    std::fs::write(dir.path().join("B/keep"), b"keep").unwrap();
    let (pair, win) = cx.add_window_view(|window, cx| {
        let model = cx.new(|_| Model::new(session.clone(), report(Location::home(), Vec::new())));
        Pair {
            first: BrowserTab::new(model.clone(), None, window, cx),
            second: BrowserTab::new(model.clone(), None, window, cx),
            model,
        }
    });
    win.run_until_parked();
    let (first, second, model) = win.read(|cx| {
        let pair = pair.read(cx);
        (pair.first.clone(), pair.second.clone(), pair.model.clone())
    });

    win.update(|window, cx| {
        first.update(cx, |tab, cx| {
            tab.open(Location::vault_root("A"), window, cx)
        });
    });
    wait_for(win, |cx| {
        let tab = first.read(cx);
        tab.pending.is_none()
            && tab.browser.location.vault.as_deref() == Some("A")
            && tab
                .browser
                .entries
                .iter()
                .any(|entry| entry.name == "notes")
    });
    let old_location = win.read(|cx| first.read(cx).browser.location.clone());
    win.update(|window, cx| {
        first.update(cx, |tab, cx| {
            tab.browser.select_only("notes".into());
            cx.notify();
        });
        second.update(cx, |tab, cx| {
            tab.open(Location::vault_root("B"), window, cx)
        });
    });
    wait_for(win, |cx| {
        let tab = second.read(cx);
        tab.pending.is_none()
            && tab.browser.location.vault.as_deref() == Some("B")
            && tab.browser.entries.iter().any(|entry| entry.name == "keep")
    });
    win.read(|cx| {
        assert_eq!(
            model.read(cx).focused_id(cx),
            Some(second.entity_id().into())
        );
    });

    let replacement_root = dir.path().join("A-replacement");
    std::fs::create_dir(&replacement_root).unwrap();
    std::fs::write(replacement_root.join("notes"), b"replacement").unwrap();
    crate::support::reload_vault_config(&dir.path().join("A.toml"), "A", &replacement_root);
    let change_slot = std::sync::Arc::new(std::sync::Mutex::new(None));
    let slot = change_slot.clone();
    let dir_path = dir.path().to_path_buf();
    win.update(|_, cx| {
        crate::runtime::spawn(cx, async move {
            let change = session.clone().add_vault(dir_path.join("A.toml")).await;
            *slot.lock().unwrap() = Some(change);
        });
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while change_slot.lock().unwrap().is_none() {
        assert!(Instant::now() < deadline, "re-registering didn't finish");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(
        change_slot
            .lock()
            .unwrap()
            .take()
            .unwrap()
            .replaced
            .as_deref(),
        Some("A")
    );

    let first_panel = gpui_component::dock::panel_handle(first.clone());
    win.update(|_window, cx| {
        registration_replaced(first_panel.as_ref(), "A", cx);
    });
    win.read(|cx| {
        let tab = first.read(cx);
        assert!(tab.browser.selection.is_empty());
        let pending = tab.pending.as_ref().expect("the tab starts reloading");
        assert_eq!(pending.vault.as_deref(), Some("A"));
        assert!(
            pending.binding.is_none(),
            "the reload binds the replacement"
        );
        assert_eq!(
            model.read(cx).focused_id(cx),
            Some(second.entity_id().into())
        );
    });
    wait_for(win, |cx| {
        let tab = first.read(cx);
        tab.pending.is_none()
            && tab.browser.location.vault.as_deref() == Some("A")
            && tab
                .browser
                .entries
                .iter()
                .any(|entry| entry.name == "notes")
            && tab.browser.location.binding != old_location.binding
    });
    win.read(|cx| {
        let tab = first.read(cx);
        assert_ne!(tab.browser.location.binding, old_location.binding);
        assert!(tab.browser.selection.is_empty());
        assert_eq!(
            model.read(cx).focused_id(cx),
            Some(second.entity_id().into()),
            "reloading must not bring the other tab forward"
        );
    });
}
