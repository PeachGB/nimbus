use super::{DecryptForm, Model, open};
use crate::browser::Location;
use crate::crypt_tools;
use crate::session::Session;
use crate::support::report;
use gpui::{AppContext as _, Context, IntoElement, Render, TestAppContext, Window, div};
use gpui_component::Root;
use gpui_component::WindowExt as _;
use nimbus_vault::crypt::CryptKey;

struct Empty;

impl Render for Empty {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

fn model(cx: &mut gpui::VisualTestContext) -> gpui::Entity<Model> {
    cx.update(|_, cx| {
        cx.new(|_| {
            Model::new(
                Session::new(Default::default()),
                report(Location::home(), Vec::new()),
            )
        })
    })
}

#[gpui::test]
fn submitting_without_an_encrypted_file_shows_a_plain_error(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (_, cx) = cx.add_window_view(|window, cx| {
        let empty = cx.new(|_| Empty);
        Root::new(empty, window, cx)
    });
    let model = model(cx);
    let form = cx.update(|window, cx| open(model, window, cx).unwrap());
    cx.run_until_parked();
    cx.update(|window, cx| {
        form.update(cx, |form, cx| {
            form.submit(window, cx);
            assert_eq!(
                form.error.as_deref(),
                Some("Choose the encrypted file to decrypt.")
            );
        });
    });
}

#[gpui::test]
fn decrypting_recovers_the_file_into_the_chosen_output(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
    let (_, cx) = cx.add_window_view(|window, cx| {
        let empty = cx.new(|_| Empty);
        Root::new(empty, window, cx)
    });
    let model = model(cx);
    let dir = tempfile::tempdir().unwrap();
    let key_path = dir.path().join("vault.key");
    let key = CryptKey::generate().unwrap();
    crypt_tools::write_new_key(&key_path, &key).unwrap();
    let input = dir.path().join("stored");
    std::fs::write(
        &input,
        nimbus_vault::crypt::encrypt_bytes(&key, b"recovered").unwrap(),
    )
    .unwrap();
    let output = dir.path().join("plain.txt");
    let form = cx.update(|window, cx| open(model.clone(), window, cx).unwrap());
    cx.run_until_parked();
    cx.update(|window, cx| {
        form.update(cx, |form: &mut DecryptForm, cx| {
            form.input.update(cx, |input, cx| {
                input.set_value(input_path(dir.path()), window, cx);
            });
            form.output.update(cx, |input, cx| {
                input.set_value(output.display().to_string(), window, cx);
            });
            form.key_file.update(cx, |input, cx| {
                input.set_value(key_path.display().to_string(), window, cx);
            });
            form.submit(window, cx);
        });
    });
    crate::support::wait_for(cx, |cx| {
        !form.read(cx).busy && model.read(cx).activity.len() == 1
    });
    cx.update(|window, cx| {
        assert!(!window.has_active_dialog(cx));
    });
    assert_eq!(std::fs::read(&output).unwrap(), b"recovered");
    cx.read(|cx| {
        let activity = &model.read(cx).activity;
        assert_eq!(
            activity.newest_first().next().unwrap().summary,
            format!("decrypted 9 bytes into {}", output.display())
        );
    });
}

fn input_path(dir: &std::path::Path) -> String {
    dir.join("stored").display().to_string()
}

#[gpui::test]
fn an_existing_output_is_left_alone_until_replace_is_turned_on(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
    let (_, cx) = cx.add_window_view(|window, cx| {
        let empty = cx.new(|_| Empty);
        Root::new(empty, window, cx)
    });
    let model = model(cx);
    let dir = tempfile::tempdir().unwrap();
    let key_path = dir.path().join("vault.key");
    let key = CryptKey::generate().unwrap();
    crypt_tools::write_new_key(&key_path, &key).unwrap();
    let input = dir.path().join("stored");
    std::fs::write(
        &input,
        nimbus_vault::crypt::encrypt_bytes(&key, b"new").unwrap(),
    )
    .unwrap();
    let output = dir.path().join("plain.txt");
    std::fs::write(&output, b"old").unwrap();
    let form = cx.update(|window, cx| open(model.clone(), window, cx).unwrap());
    cx.run_until_parked();
    cx.update(|window, cx| {
        form.update(cx, |form: &mut DecryptForm, cx| {
            form.input.update(cx, |input, cx| {
                input.set_value(input_path(dir.path()), window, cx);
            });
            form.output.update(cx, |input, cx| {
                input.set_value(output.display().to_string(), window, cx);
            });
            form.key_file.update(cx, |input, cx| {
                input.set_value(key_path.display().to_string(), window, cx);
            });
            form.submit(window, cx);
        });
    });
    crate::support::wait_for(cx, |cx| {
        let form = form.read(cx);
        !form.busy && form.error.is_some()
    });
    assert_eq!(std::fs::read(&output).unwrap(), b"old");
    cx.update(|window, cx| {
        form.update(cx, |form, cx| {
            let error = form.error.as_deref().unwrap();
            assert!(error.contains("already exists"), "{error}");
            assert!(error.contains("Replace"), "{error}");
            form.replace = true;
            form.submit(window, cx);
        });
    });
    crate::support::wait_for(cx, |cx| {
        !form.read(cx).busy && model.read(cx).activity.len() == 1
    });
    assert_eq!(std::fs::read(&output).unwrap(), b"new");
}

#[gpui::test]
fn submitting_without_exactly_one_key_source_shows_a_dialog_error(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (_, cx) = cx.add_window_view(|window, cx| {
        let empty = cx.new(|_| Empty);
        Root::new(empty, window, cx)
    });
    let model = model(cx);
    let dir = tempfile::tempdir().unwrap();
    let form = cx.update(|window, cx| open(model, window, cx).unwrap());
    cx.run_until_parked();
    cx.update(|window, cx| {
        form.update(cx, |form: &mut DecryptForm, cx| {
            form.input.update(cx, |input, cx| {
                input.set_value(input_path(dir.path()), window, cx);
            });
            form.output.update(cx, |input, cx| {
                input.set_value(
                    dir.path().join("plain.txt").display().to_string(),
                    window,
                    cx,
                );
            });

            form.submit(window, cx);
            assert_eq!(
                form.error.as_deref(),
                Some("Choose a key file or enter an environment variable holding the key.")
            );
            assert!(!form.busy);

            form.key_file.update(cx, |input, cx| {
                input.set_value("vault.key", window, cx);
            });
            form.key_env.update(cx, |input, cx| {
                input.set_value("NIMBUS_TEST_KEY", window, cx);
            });
            form.submit(window, cx);
            assert_eq!(
                form.error.as_deref(),
                Some("Use either a key file or an environment variable holding the key, not both.")
            );
            assert!(!form.busy);
        });
    });
    assert!(!dir.path().join("plain.txt").exists());
}

#[gpui::test]
fn replace_cannot_change_while_a_decrypt_is_busy(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (_, cx) = cx.add_window_view(|window, cx| {
        let empty = cx.new(|_| Empty);
        Root::new(empty, window, cx)
    });
    let model = model(cx);
    let form = cx.update(|window, cx| open(model, window, cx).unwrap());
    cx.update(|_, cx| {
        form.update(cx, |form: &mut DecryptForm, _| {
            form.busy = true;
            assert!(!form.set_replace(true));
            assert!(!form.replace);
            form.busy = false;
            assert!(form.set_replace(true));
            assert!(form.replace);
        });
    });
}
