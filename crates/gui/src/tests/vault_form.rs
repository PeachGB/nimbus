use super::{Model, open};
use crate::{browser::Location, session::Session, support::report};
use gpui::{AppContext as _, Context, IntoElement, Render, TestAppContext, Window, div};
use gpui_component::Root;
use gpui_component::WindowExt as _;
use nimbus_core::vault_creation::{KeyBackup, VaultStorage, builder::OriginKind};

struct Empty;

impl Render for Empty {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

#[gpui::test]
fn cancelling_a_vault_dialog_does_not_change_the_registry(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (_, cx) = cx.add_window_view(|window, cx| {
        let empty = cx.new(|_| Empty);
        Root::new(empty, window, cx)
    });
    let model = cx.update(|_, cx| {
        cx.new(|_| {
            Model::new(
                Session::new(Default::default()),
                report(Location::home(), Vec::new()),
            )
        })
    });
    let form = cx.update(|window, cx| open(model.clone(), window, cx).unwrap());
    cx.run_until_parked();
    cx.update(|window, cx| assert!(window.has_active_dialog(cx)));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert!(!window.has_active_dialog(cx));
        assert_eq!(form.read(cx).files.paths().count(), 0);
        assert!(model.read(cx).activity.is_empty());
    });
}

#[gpui::test]
fn cancelling_at_key_backup_leaves_no_registry_or_storage_changes(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (_, cx) = cx.add_window_view(|window, cx| {
        let empty = cx.new(|_| Empty);
        Root::new(empty, window, cx)
    });
    let model = cx.update(|_, cx| {
        cx.new(|_| {
            Model::new(
                Session::new(Default::default()),
                report(Location::home(), Vec::new()),
            )
        })
    });
    let folder = tempfile::tempdir().unwrap();
    let form = cx.update(|window, cx| {
        let form = open(model.clone(), window, cx).unwrap();
        form.update(cx, |form, cx| {
            form.name.update(cx, |input, cx| {
                input.set_value("vault-backup-test", window, cx);
            });
            form.select_origin(
                nimbus_core::vault_creation::builder::OriginKind::Fs,
                window,
                cx,
            );
            form.fields[0].1.update(cx, |input, cx| {
                input.set_value(folder.path().display().to_string(), window, cx);
            });
            form.encrypt = true;
            form.submit(window, cx);
            assert!(form.asking_backup);
            assert!(form.backup.is_some());
            assert_eq!(form.files.paths().count(), 0);
            // Use the same close path as the visible Cancel button.
            form.close(window, cx);
        });
        form
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert!(!window.has_active_dialog(cx));
        assert_eq!(form.read(cx).files.paths().count(), 0);
        assert!(model.read(cx).activity.is_empty());
    });
    assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
}

#[gpui::test]
fn turning_encryption_off_does_not_submit_the_retained_backup(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (_, cx) = cx.add_window_view(|window, cx| {
        let empty = cx.new(|_| Empty);
        Root::new(empty, window, cx)
    });
    let model = cx.update(|_, cx| {
        cx.new(|_| {
            Model::new(
                Session::new(Default::default()),
                report(Location::home(), Vec::new()),
            )
        })
    });
    let form = cx.update(|window, cx| open(model.clone(), window, cx).unwrap());
    cx.run_until_parked();
    cx.update(|window, cx| {
        form.update(cx, |form, cx| {
            form.select_origin(OriginKind::Fs, window, cx);
            form.encrypt = true;
            let mut backup = KeyBackup::generate().unwrap();
            backup.confirm();
            let expected = backup.key().to_text().as_str().to_owned();
            form.backup = Some(backup);

            // This is the unlocked state after a failed config save: the retained confirmed
            // backup is still here, but encryption is switched off before Create.
            assert!(!form.files.has_saved_config());
            form.toggle_encryption(cx);
            assert!(!form.encrypt);
            assert!(!form.asking_backup);
            assert!(form.take_submitted_backup().is_none());
            assert!(
                form.backup.is_some(),
                "turning encryption off keeps the retained backup for a later re-enable"
            );

            // Switching it back on must show that same matching backup, not make a new key
            // behind an already-written retained key file.
            form.toggle_encryption(cx);
            assert!(form.encrypt);
            assert!(form.asking_backup);
            let taken = form.take_submitted_backup().unwrap();
            assert_eq!(taken.key().to_text().as_str(), expected);
            assert_eq!(form.files.paths().count(), 0);
        });
    });
}

#[gpui::test]
fn a_changed_name_keeps_the_backup_that_will_be_submitted(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (_, cx) = cx.add_window_view(|window, cx| {
        let empty = cx.new(|_| Empty);
        Root::new(empty, window, cx)
    });
    let model = cx.update(|_, cx| {
        cx.new(|_| {
            Model::new(
                Session::new(Default::default()),
                report(Location::home(), Vec::new()),
            )
        })
    });
    let form = cx.update(|window, cx| open(model.clone(), window, cx).unwrap());
    cx.run_until_parked();
    let folder = tempfile::tempdir().unwrap();
    cx.update(|window, cx| {
        form.update(cx, |form, cx| {
            form.name.update(cx, |input, cx| {
                input.set_value("first", window, cx);
            });
            form.select_origin(OriginKind::Fs, window, cx);
            form.fields[0].1.update(cx, |input, cx| {
                input.set_value(folder.path().display().to_string(), window, cx);
            });
            form.encrypt = true;
            let mut backup = KeyBackup::generate().unwrap();
            backup.confirm();
            let expected = backup.key().to_text().as_str().to_owned();
            form.backup = Some(backup);
            form.toggle_encryption(cx);
            assert!(form.take_submitted_backup().is_none());
            form.name.update(cx, |input, cx| {
                input.set_value("second", window, cx);
            });
            form.toggle_encryption(cx);
            let mut draft = form.draft(cx).unwrap();
            assert_eq!(draft.name, "second");
            draft.backup = form.take_submitted_backup();
            assert_eq!(draft.backup.unwrap().key().to_text().as_str(), expected);
        });
    });
}

#[gpui::test]
fn returning_to_basic_resets_encryption_and_submit_never_drops_it(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (_, cx) = cx.add_window_view(|window, cx| {
        let empty = cx.new(|_| Empty);
        Root::new(empty, window, cx)
    });
    let model = cx.update(|_, cx| {
        cx.new(|_| {
            Model::new(
                Session::new(Default::default()),
                report(Location::home(), Vec::new()),
            )
        })
    });
    let folder = tempfile::tempdir().unwrap();
    cx.update(|window, cx| {
        let form = open(model.clone(), window, cx).unwrap();
        form.update(cx, |form, cx| {
            form.name.update(cx, |input, cx| {
                input.set_value("basic-after-advanced", window, cx);
            });
            form.select_origin(OriginKind::Fs, window, cx);
            form.fields[0].1.update(cx, |input, cx| {
                input.set_value(folder.path().display().to_string(), window, cx);
            });
            form.encrypt = true;

            // The switch button returns to Basic and drops the Advanced-only encryption state.
            form.switch_to_basic(cx);
            assert!(form.advanced.is_none());
            assert!(!form.encrypt);
            assert!(form.backup.is_none());
            assert!(form.fields.is_empty());
            assert!(matches!(
                form.draft(cx).unwrap().storage,
                VaultStorage::Managed
            ));

            // Even if an encryption flag survived without Advanced, Create asks for the key
            // backup instead of silently creating an unencrypted vault.
            form.encrypt = true;
            form.submit(window, cx);
            assert!(form.asking_backup);
            assert!(form.backup.is_some());
            assert_eq!(form.files.paths().count(), 0);
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| assert!(window.has_active_dialog(cx)));
}
