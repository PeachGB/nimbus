use super::*;

const ALL: [Action; 14] = [
    Action::Open,
    Action::OpenWith,
    Action::UploadFiles,
    Action::UploadFolder,
    Action::Download,
    Action::NewFolder,
    Action::NewFile,
    Action::Rename,
    Action::Delete,
    Action::Cut,
    Action::Copy,
    Action::Paste,
    Action::PasteInto,
    Action::SelectAll,
];

fn context(in_vault: bool, selected: usize, can_paste: bool) -> Context {
    Context {
        in_vault,
        selected,
        can_paste,
        one_folder: selected == 1,
        one_file: false,
    }
}

fn enabled(c: Context) -> Vec<Action> {
    ALL.into_iter().filter(|a| a.is_enabled(c)).collect()
}

const NONE: Modifiers = Modifiers {
    command: false,
    shift: false,
};
const SHIFT: Modifiers = Modifiers {
    command: false,
    shift: true,
};

/// A character key as a frontend would hand it over: whatever case it arrived in.
fn char_key(c: char) -> Key {
    Key::Char(c)
}

/// The Ctrl/Cmd label the hints use on this platform.
fn command() -> &'static str {
    if cfg!(target_os = "macos") {
        "Cmd"
    } else {
        "Ctrl"
    }
}

// --- is_enabled ---

#[test]
fn nothing_is_enabled_on_the_list_of_vaults() {
    assert_eq!(enabled(context(false, 0, false)), []);
    assert_eq!(enabled(context(false, 3, true)), []);
}

#[test]
fn with_nothing_selected_only_folder_actions_are_enabled() {
    assert_eq!(
        enabled(context(true, 0, false)),
        [
            Action::UploadFiles,
            Action::UploadFolder,
            Action::NewFolder,
            Action::NewFile,
            Action::SelectAll
        ]
    );
}

#[test]
fn one_selected_item_enables_everything_but_paste_without_a_clipboard() {
    assert_eq!(
        enabled(context(true, 1, false)),
        ALL.into_iter()
            .filter(|a| !matches!(a, Action::OpenWith | Action::Paste | Action::PasteInto))
            .collect::<Vec<_>>()
    );
}

#[test]
fn open_with_requires_one_vault_file_on_a_supported_desktop() {
    let file = Context {
        in_vault: true,
        selected: 1,
        one_file: true,
        ..Context::default()
    };
    assert_eq!(
        Action::OpenWith.is_enabled(file),
        crate::opener::HAS_APP_CHOOSER
    );
    assert!(!Action::OpenWith.is_enabled(context(true, 1, false)));
    assert!(!Action::OpenWith.is_enabled(Context {
        selected: 2,
        ..file
    }));
    assert!(!Action::OpenWith.is_enabled(Context {
        in_vault: false,
        ..file
    }));
}

#[test]
fn open_and_rename_need_exactly_one_item() {
    let many = enabled(context(true, 2, false));
    assert!(!many.contains(&Action::Open));
    assert!(!many.contains(&Action::Rename));
    for action in [Action::Download, Action::Delete, Action::Cut, Action::Copy] {
        assert!(many.contains(&action), "{action:?}");
    }
}

#[test]
fn paste_needs_a_clipboard_and_a_vault() {
    assert!(Action::Paste.is_enabled(context(true, 0, true)));
    assert!(!Action::Paste.is_enabled(context(true, 0, false)));
    assert!(!Action::Paste.is_enabled(context(false, 0, true)));
}

// --- labels and hints ---

#[test]
fn every_action_has_a_label_and_hints_match_the_shortcuts() {
    for action in ALL {
        assert!(!action.label().is_empty());
    }
    assert_eq!(
        Action::NewFolder.shortcut_hint(),
        Some(format!("{}+Shift+N", command()))
    );
    assert_eq!(Action::UploadFiles.shortcut_hint(), None);
    assert_eq!(Action::Download.shortcut_hint(), None);
}

// --- menu ---

#[test]
fn the_item_menu_acts_on_the_selection() {
    assert_eq!(
        menu(true).into_iter().flatten().collect::<Vec<_>>(),
        [
            Action::Open,
            Action::OpenWith,
            Action::Cut,
            Action::Copy,
            Action::PasteInto,
            Action::Rename,
            Action::Download,
            Action::Delete
        ]
    );
}

#[test]
fn the_empty_space_menu_acts_on_the_folder() {
    let entries = menu(false);
    assert_eq!(
        entries.iter().flatten().copied().collect::<Vec<_>>(),
        [
            Action::NewFolder,
            Action::NewFile,
            Action::Paste,
            Action::UploadFiles,
            Action::UploadFolder,
            Action::SelectAll
        ]
    );
    // Nothing on empty space needs a selection.
    for action in entries.into_iter().flatten() {
        assert!(
            action.is_enabled(context(true, 0, true)),
            "{action:?} on empty space"
        );
    }
}

// --- the shortcut table ---

#[test]
fn every_bound_action_round_trips_through_the_lookup() {
    let bound: Vec<Action> = ALL.into_iter().filter(|a| a.shortcut().is_some()).collect();
    assert_eq!(bound.len(), 8);
    for action in bound {
        let Shortcut { key, modifiers } = action.shortcut().unwrap();
        assert_eq!(shortcut(key, modifiers), Some(action), "{action:?}");
        assert_eq!(
            action.shortcut_hint(),
            action.shortcut().map(Shortcut::hint)
        );
    }
}

#[test]
fn keystrokes_use_gpui_syntax() {
    let keystroke = |action: Action| action.shortcut().unwrap().keystroke();
    assert_eq!(keystroke(Action::Open), "enter");
    assert_eq!(keystroke(Action::Rename), "f2");
    assert_eq!(keystroke(Action::Delete), "delete");
    assert_eq!(keystroke(Action::Cut), "secondary-x");
    assert_eq!(keystroke(Action::Copy), "secondary-c");
    assert_eq!(keystroke(Action::Paste), "secondary-v");
    assert_eq!(keystroke(Action::SelectAll), "secondary-a");
    assert_eq!(keystroke(Action::NewFolder), "secondary-shift-n");
}

#[test]
fn hints_name_the_keys_for_this_platform() {
    let hint = |action: Action| action.shortcut_hint().unwrap();
    assert_eq!(hint(Action::Open), "Enter");
    assert_eq!(hint(Action::Rename), "F2");
    assert_eq!(hint(Action::Delete), "Delete");
    assert_eq!(hint(Action::Cut), format!("{}+X", command()));
    assert_eq!(hint(Action::Copy), format!("{}+C", command()));
    assert_eq!(hint(Action::Paste), format!("{}+V", command()));
    assert_eq!(hint(Action::SelectAll), format!("{}+A", command()));
    assert_eq!(hint(Action::NewFolder), format!("{}+Shift+N", command()));
}

#[test]
fn shortcut_chars_are_stored_lower_case() {
    for action in ALL {
        if let Some(Shortcut {
            key: Key::Char(c), ..
        }) = action.shortcut()
        {
            assert!(c.is_ascii_lowercase(), "{action:?} uses {c:?}");
        }
    }
    assert_eq!(Key::char('N'), Key::Char('n'));
}

// --- shortcut ---

#[test]
fn named_keys_map_to_their_actions() {
    assert_eq!(shortcut(Key::Enter, NONE), Some(Action::Open));
    assert_eq!(shortcut(Key::F2, NONE), Some(Action::Rename));
    assert_eq!(shortcut(Key::Delete, NONE), Some(Action::Delete));
    assert_eq!(shortcut(Key::Escape, NONE), None);
}

#[test]
fn named_keys_fire_whatever_modifiers_are_held() {
    for modifiers in [SHIFT, Modifiers::COMMAND, Modifiers::COMMAND_SHIFT] {
        assert_eq!(shortcut(Key::Enter, modifiers), Some(Action::Open));
        assert_eq!(shortcut(Key::F2, modifiers), Some(Action::Rename));
        assert_eq!(shortcut(Key::Delete, modifiers), Some(Action::Delete));
        assert_eq!(shortcut(Key::Escape, modifiers), None);
    }
}

#[test]
fn command_letters_map_to_clipboard_and_selection_actions() {
    for (key, action) in [
        ('x', Action::Cut),
        ('c', Action::Copy),
        ('v', Action::Paste),
        ('a', Action::SelectAll),
    ] {
        assert_eq!(
            shortcut(char_key(key), Modifiers::COMMAND),
            Some(action),
            "{key}"
        );
        // With Caps Lock on the character arrives upper-case.
        assert_eq!(
            shortcut(char_key(key.to_ascii_uppercase()), Modifiers::COMMAND),
            Some(action),
            "{key} upper-case"
        );
    }
}

#[test]
fn command_shift_n_is_new_folder() {
    let both = Modifiers::COMMAND_SHIFT;
    assert_eq!(shortcut(char_key('N'), both), Some(Action::NewFolder));
    assert_eq!(shortcut(char_key('n'), both), Some(Action::NewFolder));
}

#[test]
fn letters_without_command_or_with_the_wrong_shift_do_nothing() {
    assert_eq!(shortcut(char_key('c'), NONE), None);
    assert_eq!(shortcut(char_key('c'), SHIFT), None);
    assert_eq!(shortcut(char_key('c'), Modifiers::COMMAND_SHIFT), None);
    assert_eq!(shortcut(char_key('n'), Modifiers::COMMAND), None);
    assert_eq!(shortcut(char_key('z'), Modifiers::COMMAND), None);
}

#[test]
fn is_escape_matches_only_escape() {
    assert!(is_escape(Key::Escape));
    assert!(!is_escape(Key::Enter));
    assert!(!is_escape(char_key('q')));
}
