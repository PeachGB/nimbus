use super::*;
use crate::browser::EntryKind;
use std::path::PathBuf;

fn item(name: &str, kind: EntryKind) -> Item {
    Item {
        vault: "v".to_string(),
        binding: None,
        path: PathBuf::from("/").join(name),
        name: name.to_string(),
        kind,
    }
}

fn files(names: &[&str]) -> Vec<Item> {
    names.iter().map(|n| item(n, EntryKind::File)).collect()
}

fn taken(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| n.to_string()).collect()
}

// --- name_problem ---

#[test]
fn a_new_free_name_is_fine() {
    assert_eq!(name_problem("Reports", &taken(&["Docs"]), None), None);
    assert_eq!(name_problem("notes (2).txt", &[], None), None);
}

#[test]
fn an_empty_or_blank_name_asks_for_one() {
    for input in ["", "   ", "\t"] {
        assert_eq!(
            name_problem(input, &[], None),
            Some("Type a name.".to_string()),
            "{input:?}"
        );
    }
}

#[test]
fn dot_names_are_reserved() {
    for input in [".", "..", " .. "] {
        assert_eq!(
            name_problem(input, &[], None),
            Some("That name is reserved; choose another.".to_string()),
            "{input:?}"
        );
    }
}

#[test]
fn slashes_are_refused() {
    for input in ["a/b", "a\\b", "/abs", "../up"] {
        assert_eq!(
            name_problem(input, &[], None),
            Some("A name can't contain / or \\.".to_string()),
            "{input:?}"
        );
    }
}

#[test]
fn a_name_already_in_the_folder_is_refused() {
    assert_eq!(
        name_problem("Docs", &taken(&["Docs", "x"]), None),
        Some("There's already an item called “Docs” here.".to_string())
    );
    // Surrounding spaces are trimmed before comparing.
    assert!(name_problem(" Docs ", &taken(&["Docs"]), None).is_some());
}

#[test]
fn names_differing_only_in_case_clash_only_where_case_is_folded() {
    let docs = taken(&["Docs"]);
    assert_eq!(name_problem_folding("docs", &docs, None, false), None);
    assert!(name_problem_folding("docs", &docs, None, true).is_some());
    assert_eq!(
        name_problem("docs", &docs, None).is_some(),
        crate::transfer::FOLD_CASE
    );
}

#[test]
fn a_rename_may_change_only_the_case_of_its_own_name_even_where_case_is_folded() {
    let siblings = taken(&["notes.txt", "b.txt"]);
    assert_eq!(
        name_problem_folding("Notes.txt", &siblings, Some("notes.txt"), true),
        None
    );
    assert!(name_problem_folding("B.TXT", &siblings, Some("notes.txt"), true).is_some());
}

#[test]
fn a_rename_may_keep_its_own_name_but_not_take_a_siblings() {
    let siblings = taken(&["a.txt", "b.txt"]);
    assert_eq!(name_problem("a.txt", &siblings, Some("a.txt")), None);
    assert!(name_problem("b.txt", &siblings, Some("a.txt")).is_some());
}

// --- delete_question ---

#[test]
fn delete_question_lists_up_to_three_names() {
    assert_eq!(
        delete_question(&files(&["a"])),
        "Delete “a”? This can't be undone."
    );
    assert_eq!(
        delete_question(&files(&["a", "b"])),
        "Delete “a” and “b”? This can't be undone."
    );
    assert_eq!(
        delete_question(&files(&["a", "b", "c"])),
        "Delete “a”, “b” and “c”? This can't be undone."
    );
}

#[test]
fn delete_question_counts_large_selections() {
    assert_eq!(
        delete_question(&files(&["a", "b", "c", "d"])),
        "Delete 4 items? This can't be undone."
    );
    assert_eq!(
        delete_question(&files(&["a", "b", "c", "d", "e", "f"])),
        "Delete 6 items? This can't be undone."
    );
}

#[test]
fn delete_question_warns_about_folder_contents() {
    let items = vec![
        item("a.txt", EntryKind::File),
        item("docs", EntryKind::Folder),
    ];
    assert_eq!(
        delete_question(&items),
        "Delete “a.txt” and “docs”? Folders are deleted with everything inside them. This \
         can't be undone."
    );
}

#[test]
fn control_characters_are_refused_in_the_dialog() {
    assert!(name_problem("a\0b", &[], None).is_some());
    assert!(name_problem("line\nbreak", &[], None).is_some());
}
