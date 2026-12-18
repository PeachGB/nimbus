//! Questions the dialogs ask before an action goes ahead: delete wording, name checks and how
//! to settle an edited copy that clashed with a change in the vault.

use crate::browser::Item;
use crate::transfer;

/// How to settle an edit that clashed with a change in the vault.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditChoice {
    /// Upload the edited copy beside the vault's version, as `name (2).ext`.
    KeepBoth,
    /// Write the edited copy over the vault's version.
    UseMine,
    /// Do nothing now; the copy stays on disk where the dialog said.
    Later,
}

/// Why `input` can't be the name of a new or renamed item in a folder holding `taken`, in
/// words for the user; `None` if it can. `current` is the item's own name for a rename (keeping
/// it is allowed, and just closes the dialog; so is changing only its case). Names clash as
/// [`transfer::same_name`] says on this platform.
pub fn name_problem(input: &str, taken: &[String], current: Option<&str>) -> Option<String> {
    name_problem_folding(input, taken, current, transfer::FOLD_CASE)
}

/// [`name_problem`], folding case or not as `fold_case` says.
pub fn name_problem_folding(
    input: &str,
    taken: &[String],
    current: Option<&str>,
    fold_case: bool,
) -> Option<String> {
    let name = input.trim();
    if name.is_empty() {
        return Some(String::from("Type a name."));
    }
    if name == "." || name == ".." {
        return Some(String::from("That name is reserved; choose another."));
    }
    if name.contains(['/', '\\']) {
        return Some(String::from("A name can't contain / or \\."));
    }
    if name.chars().any(char::is_control) {
        return Some(String::from("A name can't contain control characters."));
    }
    let clashes = taken
        .iter()
        .filter(|t| Some(t.as_str()) != current)
        .any(|t| transfer::same_name(t, name, fold_case));
    if Some(name) != current && clashes {
        return Some(format!("There's already an item called “{name}” here."));
    }
    None
}

/// Names a short selection directly. The dialog shows a scrollable list for larger batches.
pub fn delete_question(items: &[Item]) -> String {
    let names: Vec<String> = items.iter().map(|i| format!("“{}”", i.name)).collect();
    let listed = match names.as_slice() {
        [] => String::new(),
        [one] => one.clone(),
        [first, second] => format!("{first} and {second}"),
        [first, second, third] => format!("{first}, {second} and {third}"),
        many => format!("{} items", many.len()),
    };
    let folders = items.iter().any(Item::is_folder);
    format!(
        "Delete {listed}?{} This can't be undone.",
        if folders {
            " Folders are deleted with everything inside them."
        } else {
            ""
        }
    )
}

#[cfg(test)]
#[path = "tests/dialog.rs"]
mod tests;
