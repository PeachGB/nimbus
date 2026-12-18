//! The Tools → New Key… dialog: generates a key, shows it once for the user to back up, then
//! writes it to a new file with `nimbus-vault`'s `write_key_file`. Nothing is written until
//! the backup is confirmed, and closing or cancelling writes nothing and wipes the key.

use std::cell::Cell;
use std::path::{Path, PathBuf};

use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    dialog::DialogId,
    input::{Input, InputState},
};
use nimbus_vault::crypt::CryptKey;

use crate::crypt_tools;
use crate::notice::Level;
use crate::panels::Model;

pub(super) fn open(
    model: Entity<Model>,
    window: &mut Window,
    cx: &mut App,
) -> Option<Entity<KeygenForm>> {
    if window.has_active_dialog(cx) {
        return None;
    }
    let form = cx.new(|cx| KeygenForm::new(model, window, cx));
    let initial_focus = Cell::new(true);
    let view = form.clone();
    let id = window.open_dialog(cx, move |dialog, window, cx| {
        if initial_focus.replace(false) {
            view.read(cx)
                .path
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
        }
        dialog
            .title("New Key")
            .width(px(530.))
            .close_button(false)
            .overlay_closable(false)
            .keyboard(false)
            .child(view.clone())
    });
    form.update(cx, |form, _| form.dialog = Some(id));
    Some(form)
}

pub(super) struct KeygenForm {
    model: Entity<Model>,
    dialog: Option<DialogId>,
    path: Entity<InputState>,
    key: Option<CryptKey>,
    busy: bool,
    error: Option<String>,
}

impl KeygenForm {
    fn new(model: Entity<Model>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            model,
            dialog: None,
            path: cx.new(|cx| InputState::new(window, cx).placeholder("Path for the new key file")),
            key: None,
            busy: false,
            error: None,
        }
    }

    fn close(&mut self, window: &mut Window, cx: &mut App) {
        if !self.busy
            && let Some(id) = self.dialog
        {
            // Cancelling before the backup is confirmed writes nothing; wipe the key.
            self.key = None;
            window.close_dialog_by_id(id, cx);
        }
    }

    fn choose_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        cx.notify();
        let picker = rfd::AsyncFileDialog::new()
            .set_title("New Key File")
            .set_file_name("vault.key")
            .set_parent(window);
        cx.spawn_in(window, async move |this, cx| {
            let file = picker.save_file().await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                if let Some(file) = file {
                    let value = file.path().display().to_string();
                    this.path
                        .update(cx, |input, cx| input.set_value(value, window, cx));
                    this.error = None;
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Validates the path and generates the key in memory; the backup screen then shows it
    /// once before anything is written.
    fn generate(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.key.is_some() {
            return;
        }
        if self.path.read(cx).value().trim().is_empty() {
            self.error = Some("Choose a path for the new key file.".into());
            cx.notify();
            return;
        }
        match CryptKey::generate() {
            Ok(key) => {
                self.key = Some(key);
                self.error = None;
            }
            Err(error) => self.error = Some(format!("Couldn't generate a key. {error}")),
        }
        cx.notify();
    }

    /// Writes the backed-up key to the path in the field. An existing file is refused by
    /// `write_new_key` and named in the error; the key stays displayed so the path can be fixed.
    fn write_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(key) = self.key.clone() else {
            return;
        };
        let path = self.path.read(cx).value().trim().to_owned();
        if path.is_empty() {
            self.error = Some("Choose a path for the new key file.".into());
            cx.notify();
            return;
        }
        self.busy = true;
        self.error = None;
        cx.notify();
        let path = PathBuf::from(path);
        let written = path.clone();
        let task = crate::runtime::spawn(cx, async move {
            tokio::task::spawn_blocking(move || crypt_tools::write_new_key(&path, &key))
                .await
                .unwrap_or_else(|error| {
                    Err(anyhow::anyhow!(
                        "writing the key file stopped unexpectedly: {error}"
                    ))
                })
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await.unwrap_or_else(|error| {
                Err(anyhow::anyhow!(
                    "writing the key file stopped unexpectedly: {error}"
                ))
            });
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(()) => {
                        this.close(window, cx);
                        this.record_written(&written, cx);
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

    fn record_written(&self, path: &Path, cx: &mut Context<Self>) {
        let summary = format!("wrote a new key to {}", path.display());
        self.model.update(cx, |model, cx| {
            model
                .activity
                .push(Level::Info, summary, None, chrono::Local::now());
            cx.notify();
        });
    }
}

impl Render for KeygenForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let disabled = self.busy;
        let path = self.path.read(cx).value().trim().to_owned();
        let key_text = self.key.as_ref().map(|key| key.to_text().to_string());
        div()
            .id("new-key-form")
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
                        "Writes a new random key to a new file. Point a crypt vault's key_file \
                         at it, or use it to decrypt a stored file.",
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .child(crypt_tools::KEY_LOSS_WARNING),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_sm().child("Key file path"))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .child(Input::new(&self.path).disabled(disabled)),
                            )
                            .child(
                                Button::new("choose-key-path")
                                    .label("Choose…")
                                    .small()
                                    .disabled(disabled)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.choose_path(window, cx);
                                    })),
                            ),
                    ),
            )
            .when_some(key_text, |form, key_text| {
                form.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            "Save this key somewhere safe. You’ll need it if you lose access to \
                             the original key file.",
                        )
                        .child(
                            div()
                                .p_2()
                                .rounded_md()
                                .text_sm()
                                .bg(cx.theme().muted)
                                .child(key_text),
                        )
                        .child(
                            Button::new("copy-new-key")
                                .label("Copy Key")
                                .small()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(key) = &this.key {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            key.to_text().to_string(),
                                        ));
                                    }
                                })),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!("It will be written to {path} once you confirm.")),
                        ),
                )
            })
            .when_some(self.error.clone(), |form, error| {
                form.child(div().text_sm().text_color(cx.theme().danger).child(error))
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("cancel-new-key")
                            .label("Cancel")
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close(window, cx);
                            })),
                    )
                    .when(self.key.is_some(), |row| {
                        row.child(
                            Button::new("submit-new-key")
                                .primary()
                                .label(if self.busy {
                                    "Working…"
                                } else {
                                    "I Saved a Backup"
                                })
                                .disabled(self.busy)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.write_key(window, cx);
                                })),
                        )
                    })
                    .when(self.key.is_none(), |row| {
                        row.child(
                            Button::new("generate-new-key")
                                .primary()
                                .label(if self.busy {
                                    "Working…"
                                } else {
                                    "Create Key"
                                })
                                .disabled(self.busy)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.generate(cx);
                                })),
                        )
                    }),
            )
    }
}

#[cfg(test)]
#[path = "../tests/keygen.rs"]
mod tests;
