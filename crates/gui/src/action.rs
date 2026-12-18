//! The things the user can do to files, each reachable three ways: a toolbar button, the
//! right-click menu, and a keyboard shortcut. All three produce the same [`Action`], so a
//! command has one label, one availability rule and one handler.
//!
//! Keys and modifiers are this module's own small types rather than the toolkit's, so the
//! shortcut table can be unit-tested without a window and the frontend only has to translate a
//! key press once, at its edge.

/// Resolves Ctrl or Command against gpui's host platform. Static bindings require an
/// explicit modifier, so the shared `secondary-` spelling goes through the dynamic parser.
pub(crate) fn bind_shortcut(
    key: &str,
    action: impl gpui::Action,
    context: &str,
    cx: &gpui::App,
) -> gpui::KeyBinding {
    gpui::KeyBinding::load(
        key,
        Box::new(action),
        Some(
            gpui::KeyBindingContextPredicate::parse(context)
                .expect("valid key context")
                .into(),
        ),
        false,
        None,
        cx,
    )
    .expect("valid application shortcut")
}

/// Something to do with the selection, the clipboard, or the current folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Opens the selected folder, or the selected file in its default app.
    Open,
    OpenWith,
    UploadFiles,
    UploadFolder,
    Download,
    NewFolder,
    NewFile,
    Rename,
    Delete,
    Cut,
    Copy,
    Paste,
    PasteInto,
    SelectAll,
}

/// What an action needs in order to be offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Context {
    /// A vault is open (actions on the list of vaults itself don't exist).
    pub in_vault: bool,
    /// How many items are selected.
    pub selected: usize,
    /// Whether the clipboard holds something.
    pub can_paste: bool,
    pub one_folder: bool,
    pub one_file: bool,
}

impl Action {
    /// The label on buttons and menu entries.
    pub fn label(self) -> &'static str {
        match self {
            Action::Open => "Open",
            Action::OpenWith => "Open With…",
            Action::UploadFiles => "Upload Files…",
            Action::UploadFolder => "Upload Folder…",
            Action::Download => "Download…",
            Action::NewFolder => "New Folder",
            Action::NewFile => "New Empty File",
            Action::Rename => "Rename",
            Action::Delete => "Delete",
            Action::Cut => "Cut",
            Action::Copy => "Copy",
            Action::Paste => "Paste",
            Action::PasteInto => "Paste Into",
            Action::SelectAll => "Select All",
        }
    }

    /// The shortcut bound to this action, if it has one. Read from [`SHORTCUTS`], the same
    /// table key presses are looked up in, so a hint and its binding can't disagree.
    pub fn shortcut(self) -> Option<Shortcut> {
        SHORTCUTS
            .iter()
            .find(|(action, _)| *action == self)
            .map(|(_, shortcut)| *shortcut)
    }

    /// The shortcut as shown next to the label, if it has one.
    pub fn shortcut_hint(self) -> Option<String> {
        self.shortcut().map(Shortcut::hint)
    }

    /// Whether the action can be used right now.
    pub fn is_enabled(self, context: Context) -> bool {
        let Context {
            in_vault,
            selected,
            can_paste,
            one_folder,
            one_file,
        } = context;
        match self {
            Action::Open | Action::Rename => in_vault && selected == 1,
            Action::OpenWith => {
                crate::opener::HAS_APP_CHOOSER && in_vault && selected == 1 && one_file
            }
            Action::Download | Action::Delete | Action::Cut | Action::Copy => {
                in_vault && selected > 0
            }
            Action::UploadFiles
            | Action::UploadFolder
            | Action::NewFolder
            | Action::NewFile
            | Action::SelectAll => in_vault,
            Action::Paste => in_vault && can_paste,
            Action::PasteInto => in_vault && can_paste && one_folder,
        }
    }
}

/// The right-click menu's entries: for the selection when the click was on an item, for the
/// folder itself when it was on empty space. `None` marks a separator.
pub fn menu(on_item: bool) -> Vec<Option<Action>> {
    if on_item {
        vec![
            Some(Action::Open),
            Some(Action::OpenWith),
            None,
            Some(Action::Cut),
            Some(Action::Copy),
            Some(Action::PasteInto),
            None,
            Some(Action::Rename),
            Some(Action::Download),
            Some(Action::Delete),
        ]
    } else {
        vec![
            Some(Action::NewFolder),
            Some(Action::NewFile),
            Some(Action::Paste),
            None,
            Some(Action::UploadFiles),
            Some(Action::UploadFolder),
            None,
            Some(Action::SelectAll),
        ]
    }
}

/// A key that can stand for an action, or close something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Enter,
    F2,
    Delete,
    Escape,
    /// A character key, stored lower-case: with Caps Lock or Shift held the character arrives
    /// upper-case, and Ctrl+Shift+N must still be the N key. Build it with [`Key::char`].
    Char(char),
}

impl Key {
    /// A character key, lower-cased so look-ups don't depend on Caps Lock or Shift.
    pub fn char(c: char) -> Self {
        Key::Char(c.to_ascii_lowercase())
    }

    /// The key's name in gpui keystroke syntax.
    fn keystroke(self) -> String {
        match self {
            Key::Enter => "enter".into(),
            Key::F2 => "f2".into(),
            Key::Delete => "delete".into(),
            Key::Escape => "escape".into(),
            Key::Char(c) => c.to_ascii_lowercase().to_string(),
        }
    }

    /// The key's name as the UI shows it.
    fn hint(self) -> String {
        match self {
            Key::Enter => "Enter".into(),
            Key::F2 => "F2".into(),
            Key::Delete => "Delete".into(),
            Key::Escape => "Esc".into(),
            Key::Char(c) => c.to_ascii_uppercase().to_string(),
        }
    }
}

/// The modifiers a shortcut cares about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Modifiers {
    /// Ctrl, or Cmd on macOS.
    pub command: bool,
    pub shift: bool,
}

impl Modifiers {
    /// Command (Ctrl, or Cmd on macOS) alone.
    pub const COMMAND: Modifiers = Modifiers {
        command: true,
        shift: false,
    };
    /// Command and Shift together.
    pub const COMMAND_SHIFT: Modifiers = Modifiers {
        command: true,
        shift: true,
    };

    fn is_empty(self) -> bool {
        self == Modifiers::default()
    }
}

/// A key with the modifiers that must be held for it to stand for an action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shortcut {
    pub key: Key,
    pub modifiers: Modifiers,
}

impl Shortcut {
    const fn bare(key: Key) -> Self {
        Shortcut {
            key,
            modifiers: Modifiers {
                command: false,
                shift: false,
            },
        }
    }

    const fn command(key: Key) -> Self {
        Shortcut {
            key,
            modifiers: Modifiers::COMMAND,
        }
    }

    const fn command_shift(key: Key) -> Self {
        Shortcut {
            key,
            modifiers: Modifiers::COMMAND_SHIFT,
        }
    }

    /// The shortcut in gpui keystroke syntax: "enter", "f2", "secondary-x",
    /// "secondary-shift-n". "secondary" is gpui's name for Cmd on macOS and Ctrl elsewhere,
    /// matching [`Modifiers::command`].
    pub fn keystroke(self) -> String {
        let mut keystroke = String::new();
        if self.modifiers.command {
            keystroke.push_str("secondary-");
        }
        if self.modifiers.shift {
            keystroke.push_str("shift-");
        }
        keystroke + &self.key.keystroke()
    }

    /// The shortcut as the UI shows it next to a label: "Ctrl+Shift+N", "Enter", or on macOS
    /// "Cmd+Shift+N".
    pub fn hint(self) -> String {
        let mut hint = String::new();
        if self.modifiers.command {
            hint.push_str(if cfg!(target_os = "macos") {
                "Cmd+"
            } else {
                "Ctrl+"
            });
        }
        if self.modifiers.shift {
            hint.push_str("Shift+");
        }
        hint + &self.key.hint()
    }

    /// Whether a key press triggers this shortcut. A bare key (Enter, F2, Delete) fires
    /// whatever is held, as it always has; a chord needs exactly its modifiers, so Ctrl+Shift+C
    /// isn't Copy and Ctrl+N isn't New folder.
    fn matches(self, key: Key, modifiers: Modifiers) -> bool {
        let key = match key {
            Key::Char(c) => Key::char(c),
            other => other,
        };
        key == self.key && (self.modifiers.is_empty() || modifiers == self.modifiers)
    }
}

/// Every keyboard shortcut, the single source of truth for both key handling and the hints
/// next to labels. Character keys are lower-case.
pub(crate) const SHORTCUTS: [(Action, Shortcut); 8] = [
    (Action::Open, Shortcut::bare(Key::Enter)),
    (Action::Rename, Shortcut::bare(Key::F2)),
    (Action::Delete, Shortcut::bare(Key::Delete)),
    (Action::Cut, Shortcut::command(Key::Char('x'))),
    (Action::Copy, Shortcut::command(Key::Char('c'))),
    (Action::Paste, Shortcut::command(Key::Char('v'))),
    (Action::SelectAll, Shortcut::command(Key::Char('a'))),
    (Action::NewFolder, Shortcut::command_shift(Key::Char('n'))),
];

/// The action a key press stands for, with the usual desktop shortcuts. Letters match whatever
/// their case, since Caps Lock and Shift upper-case them.
pub fn shortcut(key: Key, modifiers: Modifiers) -> Option<Action> {
    SHORTCUTS
        .iter()
        .find(|(_, shortcut)| shortcut.matches(key, modifiers))
        .map(|(action, _)| *action)
}

/// Whether a key press is Escape, which closes menus and dialogs and clears the selection.
pub fn is_escape(key: Key) -> bool {
    key == Key::Escape
}

#[cfg(test)]
#[path = "tests/action.rs"]
mod tests;
