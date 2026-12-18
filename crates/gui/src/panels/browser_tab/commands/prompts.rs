//! Bind name and deletion prompts to the original item addresses so confirming them never
//! applies a change to whichever folder happens to be active when the dialog closes.

use std::cell::Cell;

use gpui::{App, AppContext as _, Context, Entity, Focusable, Window, div, prelude::*, px};
use gpui_component::{
    ActiveTheme as _, Disableable as _, WindowExt as _,
    button::{Button, ButtonVariant, ButtonVariants as _},
    dialog::DialogFooter,
    input::{Input, InputEvent, InputState},
};

use super::{BrowserTab, Op, Step, enqueue};
use crate::{
    browser::{Item, Location},
    dialog::{delete_question, name_problem},
    notice::Failure,
    panels::Model,
};

impl BrowserTab {
    pub(super) fn confirm_delete(
        &self,
        items: Vec<Item>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let model = self.model.clone();
        let question = delete_question(&items);
        let names: Vec<_> = items.iter().map(|item| item.name.clone()).collect();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let model = model.clone();
            let items = items.clone();
            dialog
                .title("Delete permanently")
                .description(question.clone())
                .when(names.len() > 3, |dialog| {
                    dialog.child(
                        div()
                            .id("delete-items")
                            .max_h(px(160.))
                            .overflow_y_scroll()
                            .children(names.iter().map(|name| div().child(name.clone()))),
                    )
                })
                .ok_text("Delete")
                .ok_variant(ButtonVariant::Danger)
                .show_cancel(true)
                .on_ok(move |_, _, cx| {
                    let steps = match items
                        .iter()
                        .cloned()
                        .map(delete_step)
                        .collect::<Result<Vec<_>, _>>()
                    {
                        Ok(steps) => steps,
                        Err(failure) => {
                            record_failure(&model, failure, cx);
                            return true;
                        }
                    };
                    enqueue(&model, format!("Deleting {} items", steps.len()), steps, cx);
                    true
                })
        });
    }

    pub(super) fn ask_name(&self, op: Op, window: &mut Window, cx: &mut Context<Self>) {
        let (title, submit, current) = match &op {
            Op::Rename { item } => ("Rename", "Rename", Some(item.name.clone())),
            Op::NewFolder { .. } => ("New Folder", "Create", None),
            Op::NewFile { .. } => ("New Empty File", "Create", None),
            _ => return,
        };
        let taken = self
            .browser
            .entries
            .iter()
            .map(|entry| entry.name.clone())
            .collect();
        let model = self.model.clone();
        let form = cx.new(|cx| {
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Name")
                    .default_value(current.clone().unwrap_or_default())
            });
            cx.observe(&input, |_: &mut NameForm, _, cx| cx.notify())
                .detach();
            cx.subscribe_in(
                &input,
                window,
                |form: &mut NameForm, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        form.submit(window, cx);
                    }
                },
            )
            .detach();
            NameForm {
                model,
                input,
                taken,
                current,
                op,
                submit,
            }
        });
        let first_frame = Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            if first_frame.replace(false) {
                form.read(cx)
                    .input
                    .read(cx)
                    .focus_handle(cx)
                    .focus(window, cx);
            }
            dialog.title(title).child(form.clone())
        });
    }
}

struct NameForm {
    model: Entity<Model>,
    input: Entity<InputState>,
    taken: Vec<String>,
    current: Option<String>,
    op: Op,
    submit: &'static str,
}

impl NameForm {
    fn submit(&self, window: &mut Window, cx: &mut App) {
        let value = self.input.read(cx).value();
        let name = value.trim();
        if name_problem(name, &self.taken, self.current.as_deref()).is_some() {
            return;
        }
        if Some(name) != self.current.as_deref() {
            let op = match checked_op(self.op.clone()) {
                Ok(op) => op,
                Err(failure) => {
                    record_failure(&self.model, failure, cx);
                    window.close_dialog(cx);
                    return;
                }
            };
            let step = Step {
                op,
                name: name.to_owned(),
                force: false,
            };
            enqueue(&self.model, step.describe(), vec![step], cx);
        }
        window.close_dialog(cx);
    }
}

/// A delete target with the registration it was listed against.
fn delete_step(item: Item) -> Result<Step, Failure> {
    let item = require_item(item)?;
    Ok(Step {
        name: item.name.clone(),
        op: Op::Delete { item },
        force: false,
    })
}

/// Checks that a new folder, new file or rename target already carries the registration the
/// user saw. A target without one is refused plainly instead of being bound by name at confirm
/// time, which could reach a replacement vault the user never saw.
fn checked_op(op: Op) -> Result<Op, Failure> {
    match op {
        Op::NewFolder { dest } => Ok(Op::NewFolder {
            dest: require_location(dest)?,
        }),
        Op::NewFile { dest } => Ok(Op::NewFile {
            dest: require_location(dest)?,
        }),
        Op::Rename { item } => Ok(Op::Rename {
            item: require_item(item)?,
        }),
        other => Ok(other),
    }
}

fn require_location(location: Location) -> Result<Location, Failure> {
    if location.binding.is_some() {
        Ok(location)
    } else {
        Err(open_folder_again())
    }
}

fn require_item(item: Item) -> Result<Item, Failure> {
    if item.binding.is_some() {
        Ok(item)
    } else {
        Err(open_folder_again())
    }
}

fn open_folder_again() -> Failure {
    Failure::plain("Open the folder again first.")
}

fn record_failure(model: &Entity<Model>, failure: Failure, cx: &mut App) {
    model.update(cx, |model, cx| {
        model.activity.push_failure(failure, chrono::Local::now());
        cx.notify();
    });
}

impl Render for NameForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let value = self.input.read(cx).value();
        let problem = name_problem(&value, &self.taken, self.current.as_deref());
        let disabled = problem.is_some();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(Input::new(&self.input))
            .when_some(problem.filter(|_| !value.is_empty()), |form, problem| {
                form.child(div().text_sm().text_color(cx.theme().danger).child(problem))
            })
            .child(
                DialogFooter::new()
                    .child(
                        Button::new("cancel-name")
                            .label("Cancel")
                            .on_click(|_, w, cx| w.close_dialog(cx)),
                    )
                    .child(
                        Button::new("submit-name")
                            .primary()
                            .label(self.submit)
                            .disabled(disabled)
                            .on_click(cx.listener(|form, _, w, cx| form.submit(w, cx))),
                    ),
            )
    }
}

#[cfg(test)]
#[path = "../../../tests/prompts.rs"]
mod tests;
