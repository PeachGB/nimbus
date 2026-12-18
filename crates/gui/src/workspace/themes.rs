//! The workspace selects one application-wide palette. Desktop appearance events change
//! the mode only while System is selected, so they cannot override a manual choice.

use super::palette;
use super::*;
use gpui_component::{
    Theme, ThemeRegistry,
    menu::{PopupMenu, PopupMenuItem},
};
use std::rc::Rc;

impl Workspace {
    pub(super) fn apply_theme(&mut self, window: &mut Window, cx: &mut App) {
        if let ThemeChoice::Custom(name) = &self.theme {
            if let Some(config) = self.palettes.get(name) {
                Theme::update(cx, |theme| theme.apply_config(&Rc::new(config.clone())));
                return;
            }
            self.record(
                Level::Warning,
                format!("The “{name}” theme is missing or invalid. System theme is active."),
                None,
                cx,
            );
            self.theme = ThemeChoice::System;
        }

        // System resolves to the same built-ins as the explicit Light and Dark choices.
        // Reapply the configuration so the last custom palette can't leak into either mode.
        let config = palette::builtin(&self.theme, window.appearance().into())
            .map(Rc::new)
            .unwrap_or_else(|| ThemeRegistry::global(cx).default_light_theme().clone());
        Theme::update(cx, |theme| theme.apply_config(&config));
    }

    pub(super) fn theme_menu(
        &self,
        mut menu: PopupMenu,
        weak: gpui::WeakEntity<Self>,
    ) -> PopupMenu {
        for (choice, label) in self.palettes.choices() {
            let weak = weak.clone();
            menu = menu.item(
                PopupMenuItem::new(label.to_owned())
                    .checked(self.theme == choice)
                    .on_click(move |_, window, cx| {
                        let _ = weak.update(cx, |workspace, cx| {
                            workspace.select_theme(choice.clone(), window, cx);
                        });
                    }),
            );
        }
        menu.separator().item(
            PopupMenuItem::new("Import theme…")
                .disabled(self.importing_theme)
                .on_click(move |_, window, cx| {
                    let _ = weak.update(cx, |workspace, cx| workspace.import_theme(window, cx));
                }),
        )
    }

    pub(super) fn select_theme(
        &mut self,
        choice: ThemeChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.theme = choice;
        self.apply_theme(window, cx);
        if let Some(path) = &self.path
            && let Err(error) = layout::write(path, &self.layout_file(cx))
        {
            self.record(
                Level::Error,
                "Couldn't save the selected theme.".into(),
                Some(error.to_string()),
                cx,
            );
        }
        cx.notify();
    }

    fn import_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.importing_theme {
            return;
        }
        self.importing_theme = true;
        let dir = self.themes_dir.clone();
        let background = cx.background_executor().clone();
        let picker = rfd::AsyncFileDialog::new()
            .set_title("Import theme")
            .add_filter("Theme palette", &["json"])
            .set_parent(window);
        cx.spawn_in(window, async move |this, cx| {
            let file = picker.pick_file().await;
            let result = if let Some(file) = file {
                let source = file.path().to_owned();
                Some(
                    background
                        .spawn(async move { palette::Catalog::install(&dir, &source) })
                        .await,
                )
            } else {
                None
            };
            let _ = this.update_in(cx, |workspace, window, cx| {
                workspace.importing_theme = false;
                match result {
                    Some(Ok((catalog, name))) => {
                        workspace.palettes = catalog;
                        workspace.select_theme(ThemeChoice::Custom(name), window, cx);
                    }
                    Some(Err(error)) => workspace.record(
                        Level::Error,
                        "Couldn't import the theme.".into(),
                        Some(format!("{error:#}")),
                        cx,
                    ),
                    None => {}
                }
                cx.notify();
            });
        })
        .detach();
    }
}
