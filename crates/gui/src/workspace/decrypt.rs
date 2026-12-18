//! The Tools → Decrypt File… dialog: recovers one stored object straight from its file with no
//! vault or session involved, calling `nimbus-vault`'s `decrypt_file`. Nothing is written
//! unless the whole object checks out.

use std::cell::Cell;
use std::path::PathBuf;

use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    dialog::DialogId,
    input::{Input, InputState},
};

use crate::crypt_tools::{self, DecryptRequest};
use crate::notice::Level;
use crate::panels::Model;

#[derive(Clone, Copy)]

enum Field {
    Input,
    Output,
    KeyFile,
}

pub(super) fn open(
    model: Entity<Model>,
    window: &mut Window,
    cx: &mut App,
) -> Option<Entity<DecryptForm>> {
    if window.has_active_dialog(cx) {
        return None;
    }
    let form = cx.new(|cx| DecryptForm::new(model, window, cx));
    let initial_focus = Cell::new(true);
    let view = form.clone();
    let id = window.open_dialog(cx, move |dialog, window, cx| {
        if initial_focus.replace(false) {
            view.read(cx)
                .input
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
        }
        dialog
            .title("Decrypt File")
            .width(px(530.))
            .close_button(false)
            .overlay_closable(false)
            .keyboard(false)
            .child(view.clone())
    });
    form.update(cx, |form, _| form.dialog = Some(id));
    Some(form)
}

pub(super) struct DecryptForm {
    model: Entity<Model>,
    dialog: Option<DialogId>,
    input: Entity<InputState>,
    output: Entity<InputState>,
    key_file: Entity<InputState>,
    key_env: Entity<InputState>,
    replace: bool,
    busy: bool,
    error: Option<String>,
}

impl DecryptForm {
    fn new(model: Entity<Model>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            model,
            dialog: None,
            input: cx.new(|cx| InputState::new(window, cx).placeholder("Encrypted file")),
            output: cx.new(|cx| {
                InputState::new(window, cx).placeholder("Where to save the decrypted file")
            }),
            key_file: cx
                .new(|cx| InputState::new(window, cx).placeholder("Key file written by New Key")),
            key_env: cx.new(|cx| {
                InputState::new(window, cx).placeholder("Or an environment variable's name")
            }),
            replace: false,
            busy: false,
            error: None,
        }
    }

    fn close(&self, window: &mut Window, cx: &mut App) {
        if !self.busy
            && let Some(id) = self.dialog
        {
            window.close_dialog_by_id(id, cx);
        }
    }

    fn choose(&mut self, which: Field, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        cx.notify();
        let picker = rfd::AsyncFileDialog::new().set_parent(window);
        let picker = match which {
            Field::Input => picker.set_title("Choose Encrypted File"),
            Field::Output => picker
                .set_title("Save Decrypted File As")
                .set_file_name("decrypted"),
            Field::KeyFile => picker.set_title("Choose Key File"),
        };
        cx.spawn_in(window, async move |this, cx| {
            let picked = match which {
                Field::Output => picker.save_file().await,
                Field::Input | Field::KeyFile => picker.pick_file().await,
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                if let Some(file) = picked {
                    let value = file.path().display().to_string();
                    match which {
                        Field::Input => this.input.update(cx, |input, cx| {
                            input.set_value(value, window, cx);
                        }),
                        Field::Output => this.output.update(cx, |input, cx| {
                            input.set_value(value, window, cx);
                        }),
                        Field::KeyFile => this.key_file.update(cx, |input, cx| {
                            input.set_value(value, window, cx);
                        }),
                    }
                    this.error = None;
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Applies the Replace checkbox answer only while no decrypt is in flight, so the control
    /// and the running request cannot diverge.
    fn set_replace(&mut self, replace: bool) -> bool {
        if self.busy {
            return false;
        }
        self.replace = replace;
        true
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let input = self.input.read(cx).value().trim().to_owned();
        let output = self.output.read(cx).value().trim().to_owned();
        let key_file = self.key_file.read(cx).value().trim().to_owned();
        let key_env = self.key_env.read(cx).value().trim().to_owned();
        self.error = None;
        if input.is_empty() {
            self.error = Some("Choose the encrypted file to decrypt.".into());
            cx.notify();
            return;
        }
        if output.is_empty() {
            self.error = Some("Choose where to save the decrypted file.".into());
            cx.notify();
            return;
        }
        if let Some(problem) = key_source_problem(&key_file, &key_env) {
            self.error = Some(problem.into());
            cx.notify();
            return;
        }
        let request = DecryptRequest {
            input: PathBuf::from(input),
            output: PathBuf::from(output),
            key_file: (!key_file.is_empty()).then(|| PathBuf::from(key_file)),
            key_env: (!key_env.is_empty()).then_some(key_env),
            replace: self.replace,
        };
        let destination = request.output.display().to_string();
        self.busy = true;
        cx.notify();
        let task = crate::runtime::spawn(cx, crypt_tools::decrypt(request));
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await.unwrap_or_else(|error| {
                Err(anyhow::anyhow!(
                    "the decrypt task stopped unexpectedly: {error}"
                ))
            });
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(size) => {
                        this.close(window, cx);
                        this.model.update(cx, |model, cx| {
                            model.activity.push(
                                Level::Info,
                                format!("decrypted {size} bytes into {destination}"),
                                None,
                                chrono::Local::now(),
                            );
                            cx.notify();
                        });
                    }
                    Err(error) => {
                        this.error = Some(format!("{error}"));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn field(
        &self,
        label: &'static str,
        input: &Entity<InputState>,
        which: Option<Field>,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let controls = div()
            .flex()
            .gap_2()
            .child(div().flex_1().child(Input::new(input).disabled(disabled)));
        let controls = match which {
            Some(field) => {
                let id = match field {
                    Field::Input => "pick-decrypt-input",
                    Field::Output => "pick-decrypt-output",
                    Field::KeyFile => "pick-decrypt-key-file",
                };
                controls.child(
                    Button::new(id)
                        .label("Choose…")
                        .small()
                        .disabled(disabled)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.choose(field, window, cx);
                        })),
                )
            }
            None => controls,
        };
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().text_sm().child(label))
            .child(controls)
    }
}

/// Checks that the dialog names exactly one key source before spawning a task. The core check
/// stays in `CryptKey::load`; this only turns the mismatch into dialog wording.
fn key_source_problem(key_file: &str, key_env: &str) -> Option<&'static str> {
    match (key_file.is_empty(), key_env.is_empty()) {
        (true, true) => Some("Choose a key file or enter an environment variable holding the key."),
        (false, false) => {
            Some("Use either a key file or an environment variable holding the key, not both.")
        }
        _ => None,
    }
}

impl Render for DecryptForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let disabled = self.busy;
        let weak = cx.weak_entity();
        div()
            .id("decrypt-form")
            .flex()
            .flex_col()
            .gap_3()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    this.close(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        "Decrypts one stored file straight from its file, without a vault. \
                         Nothing is written unless the whole file checks out.",
                    ),
            )
            .child(self.field(
                "Encrypted file",
                &self.input,
                Some(Field::Input),
                disabled,
                cx,
            ))
            .child(self.field(
                "Save decrypted file to",
                &self.output,
                Some(Field::Output),
                disabled,
                cx,
            ))
            .child(self.field(
                "Key file",
                &self.key_file,
                Some(Field::KeyFile),
                disabled,
                cx,
            ))
            .child(self.field(
                "or environment variable holding the key",
                &self.key_env,
                None,
                disabled,
                cx,
            ))
            .child(
                Checkbox::new("decrypt-replace")
                    .label("Replace an existing output file")
                    .checked(self.replace)
                    .disabled(disabled)
                    .on_change(move |checked, _, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            if this.set_replace(*checked) {
                                cx.notify();
                            }
                        });
                    }),
            )
            .when_some(self.error.clone(), |form, error| {
                form.child(div().text_sm().text_color(cx.theme().danger).child(error))
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("cancel-decrypt")
                            .label("Cancel")
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close(window, cx);
                            })),
                    )
                    .child(
                        Button::new("submit-decrypt")
                            .primary()
                            .label(if self.busy { "Working…" } else { "Decrypt" })
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.submit(window, cx);
                            })),
                    ),
            )
    }
}

#[cfg(test)]
#[path = "../tests/decrypt.rs"]
mod tests;
