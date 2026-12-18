//! Terminal-side helpers for running things the TUI opens. The launching itself is shared with
//! the other frontends in `nimbus_core::opener`; only giving the terminal back is specific to
//! this one.

use std::io::Write;

/// Holds the terminal after a program has run, until a key is pressed.
///
/// Reclaiming the alt screen wipes everything the program printed, so without this pause anything
/// short-lived would flash past on its way back to the TUI. Enables raw mode only for the read,
/// so a single keypress is enough and the terminal is left as it was found (not in the alt
/// screen — the caller's `ratatui::init()` takes it back from here).
pub fn wait_for_key() {
    let mut stdout = std::io::stdout();
    let _ = write!(stdout, "\n[press any key to return to nimbus]");
    let _ = stdout.flush();

    let raw = crossterm::terminal::enable_raw_mode().is_ok();
    while let Ok(event) = crossterm::event::read() {
        if let crossterm::event::Event::Key(key) = event
            && key.kind == crossterm::event::KeyEventKind::Press
        {
            break;
        }
    }
    if raw {
        let _ = crossterm::terminal::disable_raw_mode();
    }
}
