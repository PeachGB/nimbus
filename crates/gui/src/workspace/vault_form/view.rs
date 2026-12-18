//! Layout and controls for the basic, advanced, and key-backup screens.

use super::*;
use gpui_component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    input::Input,
};

impl VaultForm {
    fn basic_controls(&self, disabled: bool, cx: &mut Context<Self>) -> Div {
        let (label, folder) = match self.folder.as_ref() {
            Some(path) => ("Existing folder", path.display().to_string()),
            None => (
                "Managed folder",
                "Nimbus creates a folder for this vault.".into(),
            ),
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().font_semibold().child(label))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(folder),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new("choose-vault-folder")
                            .label("Choose Folder…")
                            .small()
                            .disabled(disabled)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.choose_folder(window, cx)),
                            ),
                    )
                    .when(self.folder.is_some(), |row| {
                        row.child(
                            Button::new("use-managed-vault-folder")
                                .label("Use Managed Folder")
                                .small()
                                .disabled(disabled)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.folder = None;
                                    cx.notify();
                                })),
                        )
                    }),
            )
    }

    fn advanced_controls(&self, origin: OriginKind, disabled: bool, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div().flex().flex_wrap().gap_1().children(
                    OriginKind::ALL
                        .into_iter()
                        .enumerate()
                        .map(|(index, kind)| {
                            Button::new(("vault-origin", index))
                                .label(origin_label(kind))
                                .small()
                                .selected(origin == kind)
                                .disabled(disabled)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.select_origin(kind, window, cx)
                                }))
                        }),
                ),
            )
            .children(
                self.fields
                    .iter()
                    .map(|(spec, input)| field(field_label(spec), input, disabled)),
            )
            .child(field("Root ID (optional)", &self.root_id, disabled))
            .child(
                Button::new("encrypt-new-vault")
                    .label(if self.encrypt {
                        "Encryption on"
                    } else {
                        "Encrypt Vault"
                    })
                    .selected(self.encrypt)
                    .small()
                    .disabled(disabled)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_encryption(cx);
                    })),
            )
    }

    fn backup_controls(&self, cx: &mut Context<Self>) -> Div {
        let Some(backup) = &self.backup else {
            return div();
        };
        let key = SharedString::from(backup.key().to_text().as_str());
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child("Save this key somewhere safe. You’ll need it if you lose access to the original key file.")
            .child(
                div()
                    .p_2()
                    .rounded_md()
                    .text_sm()
                    .bg(cx.theme().muted)
                    .child(key),
            )
            .child(Button::new("copy-new-vault-key").label("Copy Key").on_click(
                cx.listener(|this, _, _, cx| {
                    if let Some(backup) = &this.backup {
                        cx.write_to_clipboard(ClipboardItem::new_string(backup.key().to_text().to_string()));
                    }
                }),
            ))
    }
}

impl Render for VaultForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let locked = self.files.has_saved_config();
        let disabled = self.busy || locked;
        let content = if self.asking_backup {
            self.backup_controls(cx)
        } else {
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(field("Name", &self.name, disabled))
                .child(match self.advanced {
                    Some(origin) => self.advanced_controls(origin, disabled, cx),
                    None => self.basic_controls(disabled, cx),
                })
        };
        let button = if self.busy {
            "Working…"
        } else if self.asking_backup {
            "I Saved a Backup"
        } else if locked {
            "Retry"
        } else {
            "Create"
        };
        div()
            .id("new-vault-form")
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
                    .id("new-vault-fields")
                    .max_h((window.viewport_size().height - px(240.)).max(px(120.)))
                    .overflow_y_scroll()
                    .child(content),
            )
            .when_some(self.error.clone(), |d, error| {
                d.child(div().text_sm().text_color(cx.theme().danger).child(error))
            })
            .when(locked, |d| {
                d.child(
                    div()
                        .id("saved-vault-paths")
                        .max_h(px(100.))
                        .overflow_y_scroll()
                        .text_sm()
                        .child("Saved paths")
                        .children(
                            self.files
                                .paths()
                                .map(|path| div().child(path.display().to_string())),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .when(!self.asking_backup, |d| {
                        d.child(
                            Button::new("switch-vault-form")
                                .label(if self.advanced.is_some() {
                                    "Basic"
                                } else {
                                    "Advanced…"
                                })
                                .disabled(disabled)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if this.advanced.is_some() {
                                        this.switch_to_basic(cx);
                                    } else {
                                        this.select_origin(OriginKind::Fs, window, cx);
                                    }
                                })),
                        )
                    })
                    .child(
                        Button::new("cancel-vault")
                            .label("Cancel")
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, window, cx| this.close(window, cx))),
                    )
                    .child(
                        Button::new("submit-vault")
                            .primary()
                            .label(button)
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
    }
}

fn field(label: impl Into<SharedString>, input: &Entity<InputState>, disabled: bool) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(div().text_sm().child(label.into()))
        .child(Input::new(input).disabled(disabled))
}

fn origin_label(origin: OriginKind) -> &'static str {
    match origin {
        OriginKind::Fs => "Filesystem",
        OriginKind::Http => "HTTP",
        OriginKind::S3 => "S3",
        OriginKind::Command => "Command",
        OriginKind::Vault => "Nested Vault",
    }
}
