//! Vault actions are window-wide. Tabs retain their locations except when a vault they
//! are showing is forgotten or reloaded, or the user asks to open a newly registered vault.

use super::*;
use crate::{browser::Location, notice::Failure, panels::VaultAction, session::VaultChange};
use gpui_component::WindowExt as _;

/// What a retired registration does to browser tabs that showed or loaded it.
#[derive(Clone, Copy)]
enum RetiredTabs {
    /// A forgotten vault: tabs return to My vaults.
    Home,
    /// A reloaded vault: tabs reload the same vault unbound against its replacement.
    Reload,
}

impl Workspace {
    pub(super) fn vault_action(
        &mut self,
        _: &Entity<Model>,
        action: &VaultAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if (self.forgetting_vault || self.adding_vault)
            && !matches!(action, VaultAction::Created(_))
        {
            return;
        }
        match action {
            VaultAction::New => {
                vault_form::open(self.model.clone(), window, cx);
            }

            VaultAction::AddExisting => self.add_existing_vault(window, cx),
            VaultAction::Forget(name) => self.confirm_forget(name.clone(), window, cx),
            VaultAction::Created(name) => self.open_registered(name, window, cx),
        }
    }

    fn open_registered(&self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let browser = self.reveal(Kind::Browser, window, cx);
        for panel in self.browsers(cx) {
            if panel.panel_id(cx) != browser.panel_id(cx) {
                panels::registry_changed(panel.as_ref(), None, cx);
            }
        }
        panels::navigate(browser.as_ref(), Location::vault_root(name), window, cx);
    }

    fn add_existing_vault(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        self.adding_vault = true;
        let session = self.model.read(cx).session.clone();
        let picker = rfd::AsyncFileDialog::new()
            .set_title("Add Existing Vault")
            .add_filter("Vault config", &["toml"])
            .set_parent(window);
        cx.spawn_in(window, async move |this, cx| {
            let path = picker.pick_file().await;
            let Some(path) = path else {
                let _ = this.update(cx, |this, _| this.adding_vault = false);
                return;
            };
            let job = cx.update(|_, cx| {
                crate::runtime::spawn(cx, session.add_vault(path.path().to_path_buf()))
            });
            let Ok(job) = job else {
                return;
            };
            let change = job.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.adding_vault = false;
                this.finish_added_vault(change, window, cx);
            });
        })
        .detach();
    }

    /// Applies the result of Add Existing. A new vault opens like before; a config that
    /// replaced an already registered vault retires the old registration and reloads its tabs
    /// in place, without bringing a hidden tab forward.
    pub(super) fn finish_added_vault(
        &mut self,
        change: Result<VaultChange, tokio::task::JoinError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((name, replaced)) = self.record_vault_change(change, cx) {
            if replaced.is_some() {
                self.retire_vault_registration(&name, RetiredTabs::Reload, cx);
                self.record(
                    Level::Info,
                    format!(
                        "Reloaded “{name}”. Cut or copied items and selections from before were cleared."
                    ),
                    None,
                    cx,
                );
            } else {
                self.record(Level::Info, format!("Added “{name}”."), None, cx);
                self.open_registered(&name, window, cx);
            }
        }
    }

    fn confirm_forget(&self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let workspace = cx.weak_entity();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let workspace = workspace.clone();
            let name = name.clone();
            dialog
                .title(format!("Forget “{name}”?"))
                .description("Nimbus will remove its registration. Its config and files stay where they are. Open edits will be kept on this computer.")
                .ok_text("Forget Vault")
                .show_cancel(true)
                .on_ok(move |_, window, cx| {
                    let _ = workspace.update(cx, |workspace, cx| {
                        workspace.forget_confirmed(name.clone(), window, cx);
                    });
                    true
                })
        });
    }

    pub(super) fn forget_confirmed(
        &mut self,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Complete pending writes before removing the old name. Pausing new file actions and
        // edit checks until retirement prevents them reaching a later registration of that name.
        if self.forgetting_vault
            || self.adding_vault
            || self.preparing_transfers > 0
            || self.opening_files > 0
            || self.edit_prompt.is_some()
            || self.editing.checks_in_flight()
            || !self.model.read(cx).jobs.is_idle()
        {
            self.record(
                Level::Warning,
                "Wait for current file actions to finish, then try forgetting the vault again."
                    .into(),
                None,
                cx,
            );
            return;
        }
        self.forgetting_vault = true;
        let session = self.model.read(cx).session.clone();
        let job = crate::runtime::spawn(cx, session.forget_vault(name));
        cx.spawn_in(window, async move |this, cx| {
            let change = job.await;
            let _ = this.update_in(cx, |this, _, cx| {
                if let Some((name, _)) = this.record_vault_change(change, cx) {
                    this.retire_vault_registration(&name, RetiredTabs::Home, cx);
                    this.record(Level::Info, format!("Forgot “{name}”."), None, cx);
                }
                this.forgetting_vault = false;
            });
        })
        .detach();
    }

    /// Retires the old registration of `name`, whether it was forgotten or replaced by a reload:
    /// clipboard items for the vault and its sync state are dropped, the forgotten generation is
    /// bumped so pending pickers and sync completions are refused, watched edits become kept
    /// local copies with their notice, and every tab showing or loading the vault moves off the
    /// old registration without being focused.
    fn retire_vault_registration(&mut self, name: &str, tabs: RetiredTabs, cx: &mut Context<Self>) {
        self.model.update(cx, |model, cx| {
            model.forget_vault_items(name);
            cx.notify();
        });
        self.keep_forgotten_edits(name, cx);
        for panel in self.browsers(cx) {
            match tabs {
                RetiredTabs::Home => panels::registry_changed(panel.as_ref(), Some(name), cx),
                RetiredTabs::Reload => panels::registration_replaced(panel.as_ref(), name, cx),
            }
        }
    }

    fn record_vault_change(
        &self,
        change: Result<VaultChange, tokio::task::JoinError>,
        cx: &mut Context<Self>,
    ) -> Option<(String, Option<String>)> {
        match change {
            Ok(change) => {
                let replaced = change.replaced.clone();
                self.model.update(cx, |model, cx| {
                    model.registry_changed(&change);
                    cx.notify();
                });
                change.result.ok().map(|name| (name, replaced))
            }
            Err(error) => {
                let failure = Failure::new("Couldn't change the vault registry.", &error.into());
                self.record(Level::Error, failure.summary, failure.detail, cx);
                None
            }
        }
    }
}
