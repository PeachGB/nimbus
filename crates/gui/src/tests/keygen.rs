use super::{Model, open};
use crate::{browser::Location, session::Session, support::report};
use gpui::{AppContext as _, Context, IntoElement, Render, TestAppContext, Window, div};
use gpui_component::Root;
use gpui_component::WindowExt as _;

struct Empty;

impl Render for Empty {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

#[gpui::test]
fn escape_before_confirming_the_backup_writes_nothing_and_wipes_the_key(cx: &mut TestAppContext) {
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
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vault.key");
    let form = cx.update(|window, cx| open(model.clone(), window, cx).unwrap());
    cx.run_until_parked();
    cx.update(|window, cx| {
        form.update(cx, |form, cx| {
            form.path.update(cx, |input, cx| {
                input.set_value(path.display().to_string(), window, cx);
            });
            form.generate(cx);
            assert!(form.key.is_some());
            assert!(!path.exists());
        });
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert!(!window.has_active_dialog(cx));
        assert!(form.read(cx).key.is_none());
        assert!(model.read(cx).activity.is_empty());
    });
    assert!(!path.exists());
}

#[gpui::test]
fn confirming_the_backup_writes_a_key_file_and_records_the_cli_wording(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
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
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vault.key");
    let form = cx.update(|window, cx| open(model.clone(), window, cx).unwrap());
    cx.run_until_parked();
    cx.update(|window, cx| {
        form.update(cx, |form, cx| {
            form.path.update(cx, |input, cx| {
                input.set_value(path.display().to_string(), window, cx);
            });
            form.generate(cx);
            assert!(form.key.is_some());
            assert!(!path.exists());
            form.write_key(window, cx);
        });
    });
    crate::support::wait_for(cx, |cx| model.read(cx).activity.len() == 1);
    cx.update(|window, cx| {
        assert!(!window.has_active_dialog(cx));
    });
    cx.read(|cx| {
        let activity = &model.read(cx).activity;
        assert_eq!(
            activity.newest_first().next().unwrap().summary,
            format!("wrote a new key to {}", path.display())
        );
    });
    assert!(nimbus_vault::crypt::CryptKey::load(Some(&path), None).is_ok());
}

#[gpui::test]
fn a_key_path_that_exists_is_refused_and_the_key_stays_for_another_path(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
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
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vault.key");
    std::fs::write(&path, b"existing").unwrap();
    let form = cx.update(|window, cx| open(model.clone(), window, cx).unwrap());
    cx.run_until_parked();
    cx.update(|window, cx| {
        form.update(cx, |form, cx| {
            form.path.update(cx, |input, cx| {
                input.set_value(path.display().to_string(), window, cx);
            });
            form.generate(cx);
            form.write_key(window, cx);
        });
    });
    crate::support::wait_for(cx, |cx| {
        let form = form.read(cx);
        !form.busy && form.error.is_some()
    });
    cx.update(|window, cx| {
        assert!(window.has_active_dialog(cx));
        form.update(cx, |form, cx| {
            let error = form.error.as_deref().unwrap();
            assert!(error.contains("already exists"), "{error}");
            assert!(error.contains("never replaces a key file"), "{error}");
            assert!(form.key.is_some(), "the key is kept to retry another path");
            form.close(window, cx);
        });
    });
    assert_eq!(std::fs::read(&path).unwrap(), b"existing");
}
