//! What closing the window does, step by step. The window never refuses to go: a second close
//! exits whether or not the first one's save got through, after one more brief try if it
//! failed; edits that didn't reach their vault are named before the app goes.
//!
//! Pure state; [`crate::workspace`] runs the steps it decides on.

/// Where closing the window has got to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Closing {
    /// Nobody asked to close.
    #[default]
    No,
    /// The first close is writing back the last edits and saving the session; closing again
    /// exits without waiting for it.
    Saving,
    /// That save failed (a vault was busy, say); closing again tries once more, briefly.
    /// Starting new work once nothing is pending returns closing to `No`, so its close gets a
    /// full try; work added while earlier work is still pending leaves it `SaveFailed`.
    SaveFailed,
    /// The last, short try is running; the app exits when it ends, or on another close.
    FinalSave,
    /// Saved (or given up on), with edits that aren't in the vault: the window says where their
    /// copies are kept. Quitting, or closing again, exits; Stay goes back to `No`.
    Leaving,
}

/// What a close request does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Close {
    /// Write back the last edits and save the session, then exit once that's done.
    Save,
    /// Try once more, briefly, then exit whatever happens.
    FinalSave,
    /// Exit now, without saving.
    Exit,
}

impl Closing {
    /// What a close request does from here, and where closing gets to. The first saves; one
    /// while that save is still waiting exits; one after it failed tries once more, briefly,
    /// since the vault that was busy may have finished; one during that last try, or while the
    /// window is naming the edits left behind, exits.
    pub fn close(self) -> (Closing, Close) {
        match self {
            Closing::No => (Closing::Saving, Close::Save),
            Closing::Saving | Closing::FinalSave | Closing::Leaving => (self, Close::Exit),
            Closing::SaveFailed => (Closing::FinalSave, Close::FinalSave),
        }
    }
}

#[cfg(test)]
#[path = "tests/closing.rs"]
mod tests;
