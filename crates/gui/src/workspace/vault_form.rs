//! The dialog owns every answer until Create. Neither choosing a storage folder nor
//! leaving the backup screen writes anything to disk.

use crate::{
    notice::{Failure, Level},
    panels::{Model, VaultAction},
    session::VaultChange,
};
use gpui::{prelude::*, *};
use gpui_component::{WindowExt as _, dialog::DialogId, input::InputState};
use nimbus_core::vault_creation::{
    KeyBackup, SavedVaultFiles, VaultDraft, VaultStorage,
    builder::{FieldSpec, OriginKind},
    validate_name,
};
use std::{cell::Cell, path::PathBuf};

pub(super) fn open(
    model: Entity<Model>,
    window: &mut Window,
    cx: &mut App,
) -> Option<Entity<VaultForm>> {
    if window.has_active_dialog(cx) {
        return None;
    }
    let form = cx.new(|cx| VaultForm::new(model, window, cx));
    let initial_focus = Cell::new(true);
    let view = form.clone();
    let id = window.open_dialog(cx, move |dialog, window, cx| {
        if initial_focus.replace(false) {
            view.read(cx)
                .name
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
        }
        dialog
            .title("New Vault")
            .width(px(530.))
            .close_button(false)
            .overlay_closable(false)
            .keyboard(false)
            .child(view.clone())
    });
    form.update(cx, |form, _| form.dialog = Some(id));
    Some(form)
}

pub(super) struct VaultForm {
    model: Entity<Model>,
    dialog: Option<DialogId>,
    name: Entity<InputState>,
    root_id: Entity<InputState>,
    folder: Option<PathBuf>,
    advanced: Option<OriginKind>,
    fields: Vec<(FieldSpec, Entity<InputState>)>,
    encrypt: bool,
    asking_backup: bool,
    backup: Option<KeyBackup>,
    busy: bool,
    files: SavedVaultFiles,
    error: Option<String>,
}

impl VaultForm {
    fn new(model: Entity<Model>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            model,
            dialog: None,
            name: cx.new(|cx| InputState::new(window, cx).placeholder("Vault name")),
            root_id: cx.new(|cx| InputState::new(window, cx).placeholder("/")),
            folder: None,
            advanced: None,
            fields: Vec::new(),
            encrypt: false,
            asking_backup: false,
            backup: None,
            busy: false,
            files: SavedVaultFiles::default(),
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

    fn select_origin(&mut self, origin: OriginKind, window: &mut Window, cx: &mut Context<Self>) {
        if self.advanced == Some(origin) {
            return;
        }
        self.advanced = Some(origin);
        self.fields = origin
            .fields()
            .into_iter()
            .map(|spec| {
                let input = cx.new(|cx| InputState::new(window, cx));
                (spec, input)
            })
            .collect();
        self.error = None;
        cx.notify();
    }

    /// Returning to Basic discards the Advanced answers, including encryption and any generated
    /// backup, so Create builds exactly the unencrypted managed or existing-folder vault the
    /// Basic screen describes.
    fn switch_to_basic(&mut self, cx: &mut Context<Self>) {
        self.advanced = None;
        self.fields.clear();
        self.encrypt = false;
        self.asking_backup = false;
        self.backup = None;
        self.error = None;
        cx.notify();
    }

    fn toggle_encryption(&mut self, cx: &mut Context<Self>) {
        self.encrypt = !self.encrypt;
        if !self.encrypt {
            self.asking_backup = false;
        } else if self.backup.is_some() {
            // A retained backup belongs to a key file already written for this draft; show it
            // again before re-enabling encryption instead of silently generating another key.
            self.asking_backup = true;
        }
        cx.notify();
    }

    fn choose_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.busy = true;
        cx.notify();
        let picker = rfd::AsyncFileDialog::new()
            .set_title("Choose Vault Storage")
            .set_parent(window);
        cx.spawn_in(window, async move |this, cx| {
            let folder = picker.pick_folder().await;
            let _ = this.update_in(cx, |this, _, cx| {
                this.busy = false;
                if let Some(folder) = folder {
                    this.folder = Some(folder.path().to_path_buf());
                    this.error = None;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn draft(&self, cx: &App) -> anyhow::Result<VaultDraft> {
        let name = self.name.read(cx).value().trim().to_owned();
        validate_name(&name)?;
        let storage = if let Some(origin) = self.advanced {
            let values = self
                .fields
                .iter()
                .map(|(spec, input)| {
                    let value = input.read(cx).value().trim().to_owned();
                    if !spec.optional && value.is_empty() {
                        anyhow::bail!("Enter a value for {}.", field_label(spec));
                    }
                    Ok((spec.key.to_owned(), value))
                })
                .collect::<anyhow::Result<_>>()?;
            VaultStorage::Advanced(Box::new(origin.build(&values)))
        } else if let Some(folder) = &self.folder {
            VaultStorage::Existing(folder.clone())
        } else {
            VaultStorage::Managed
        };
        let root_id = if self.advanced.is_some() {
            self.root_id.read(cx).value().trim().to_owned()
        } else {
            String::new()
        };
        Ok(VaultDraft {
            name,
            root_id,
            storage,
            backup: None,
        })
    }

    /// The backup this submit actually sends, keeping a retained one on the form while
    /// encryption is off so re-enabling can show the same key again.
    fn take_submitted_backup(&mut self) -> Option<KeyBackup> {
        if self.encrypt {
            self.backup.take()
        } else {
            None
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let mut draft = match self.draft(cx) {
            Ok(draft) => draft,
            Err(error) => {
                self.error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        // Gate on `encrypt` itself, not on Advanced being open: whatever state the form is in,
        // Create must never quietly build an unencrypted vault from an encrypted request.
        if self.encrypt && self.backup.is_none() {
            match KeyBackup::generate() {
                Ok(backup) => {
                    self.backup = Some(backup);
                    self.asking_backup = true;
                    self.error = None;
                }
                Err(error) => self.error = Some(format!("Couldn't generate a key. {error}")),
            }
            cx.notify();
            return;
        }
        if self.asking_backup {
            if let Some(backup) = &mut self.backup {
                backup.confirm();
            }
            self.asking_backup = false;
        }
        self.busy = true;
        self.error = None;
        cx.notify();

        let submitted_encrypted = self.encrypt;
        draft.backup = self.take_submitted_backup();
        let session = self.model.read(cx).session.clone();
        let files = std::mem::take(&mut self.files);
        let job = crate::runtime::spawn(cx, async move {
            // Keep the backed-up key available if the operation fails before writing it.
            let backup = draft.backup.clone();
            let (change, files) = session.create_vault(draft, files).await;
            (change, files, backup)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = job.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok((change, files, backup)) => {
                        this.files = files;
                        if submitted_encrypted {
                            this.backup = backup;
                        }
                        this.finish(change, window, cx);
                    }
                    Err(error) => this.error = Some(format!("Couldn't create the vault. {error}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn finish(&mut self, change: VaultChange, window: &mut Window, cx: &mut Context<Self>) {
        self.model.update(cx, |model, cx| {
            model.registry_changed(&change);
            cx.notify();
        });
        match change.result {
            Ok(name) => {
                self.backup = None;
                self.close(window, cx);
                self.model.update(cx, |model, cx| {
                    model.activity.push(
                        Level::Info,
                        format!("Created “{name}”."),
                        None,
                        chrono::Local::now(),
                    );
                    cx.emit(VaultAction::Created(name));
                    cx.notify();
                });
            }
            Err(Failure {
                summary, detail, ..
            }) => {
                self.error = Some(detail.unwrap_or(summary));
                // With no files to recover, let the user change all answers, including
                // whether encryption is needed. Retry will show the new key for backup.
                if self.files.paths().next().is_none() {
                    self.backup = None;
                }
            }
        }
    }
}

fn field_label(field: &FieldSpec) -> &'static str {
    field
        .label
        .strip_suffix(" (tab to complete)")
        .unwrap_or(field.label)
}

mod view;

#[cfg(test)]
#[path = "../tests/vault_form.rs"]
mod tests;
