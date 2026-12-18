//! Details keeps at most one preview. The selection includes the tab and the listing metadata,
//! and every request gets a generation so an A → B → A selection cannot show an old result.

use gpui::{App, Context, Div, Entity, EntityId, ObjectFit, div, img, prelude::*, px};
use gpui_component::ActiveTheme as _;

use super::{Model, sidebar::SidePanel};
use crate::browser::{Entry, EntryKind, Item};
use crate::session::{PREVIEW_LIMIT, Preview};

#[derive(PartialEq, Eq)]
struct Selection {
    tab: EntityId,
    item: Item,
    entry: Entry,
}

#[derive(Default)]
pub(super) struct PreviewState {
    selection: Option<Selection>,
    generation: u64,
    result: Option<Preview>,
    pending: bool,
}

impl PreviewState {
    fn start(&mut self, selection: Option<Selection>) -> Option<(u64, Item)> {
        if self.selection == selection {
            return None;
        }
        self.generation += 1;
        self.pending = false;
        self.result = None;
        self.selection = selection;
        let selection = self.selection.as_ref()?;
        if selection
            .entry
            .size
            .is_some_and(|size| size > PREVIEW_LIMIT as u64)
        {
            return None;
        }
        self.pending = true;
        Some((self.generation, selection.item.clone()))
    }

    fn finish(&mut self, generation: u64, result: Option<Preview>) {
        if self.generation == generation {
            self.pending = false;
            self.result = result;
        }
    }

    pub(super) fn render(&self, cx: &App) -> Div {
        match &self.result {
            Some(Preview::Text(text)) if !text.is_empty() => {
                div().font_family("monospace").text_sm().child(text.clone())
            }
            Some(Preview::Image(image)) => div().child(
                img(image.clone())
                    .w_full()
                    .max_h(px(320.))
                    .object_fit(ObjectFit::Contain),
            ),
            None if self.pending => div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child("Loading preview…"),
            _ => div(),
        }
    }
}

impl SidePanel {
    pub(super) fn update_preview(&mut self, model: &Entity<Model>, cx: &mut Context<Self>) {
        let Some((generation, item)) = self.preview.start(selected_file(model.read(cx), cx)) else {
            return;
        };
        let session = model.read(cx).session.clone();
        let model = model.clone();
        let task = crate::runtime::spawn(cx, session.preview(item));
        cx.spawn(async move |panel, cx| {
            let Ok(result) = task.await else {
                return;
            };
            let _ = panel.update(cx, |panel, cx| {
                match result {
                    Ok(result) => panel.preview.finish(generation, result),
                    Err(failure) => {
                        let current = panel.preview.generation == generation;
                        panel.preview.finish(generation, None);
                        if current {
                            model.update(cx, |model, cx| {
                                model.activity.push_failure(failure, chrono::Local::now());
                                cx.notify();
                            });
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn selected_file(model: &Model, cx: &App) -> Option<Selection> {
    let tab = model.focused()?;
    let tab_view = tab.read(cx);
    if tab_view.pending.is_some() {
        return None;
    }
    let browser = &tab_view.browser;
    if browser.selection.len() != 1 {
        return None;
    }
    let entry = browser.entry(browser.selection.first()?)?;
    if entry.kind != EntryKind::File {
        return None;
    }
    Some(Selection {
        tab: tab.entity_id(),
        item: browser.item(entry)?,
        entry: entry.clone(),
    })
}

#[cfg(test)]
#[path = "../tests/preview.rs"]
mod tests;
