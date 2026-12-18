//! The history behind the Transfers & activity panel: every warning from nimbus-core and every
//! failed action, kept for the session so a message that scrolled by can still be read, plus a
//! count of errors the user hasn't looked at yet for the panel's badge.
//!
//! Pure state: the panel draws it, and the workspace records entries through the shared model.

use chrono::{DateTime, Local};

use crate::notice::{Failure, Level, parse_core_warning};

/// How many entries are kept. Older ones are dropped: the history is for the session at hand,
/// not a log file.
pub const LIMIT: usize = 500;

/// One line of the history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Unique within a run.
    pub id: u64,
    /// When it last happened.
    pub at: DateTime<Local>,
    pub level: Level,
    pub summary: String,
    pub detail: Option<String>,
    /// How many times in a row it happened: clicking a broken folder five times leaves one
    /// line that says so, not five.
    pub count: u32,
}

#[derive(Debug, Default)]
pub struct Activity {
    /// Oldest first.
    entries: Vec<Entry>,
    next_id: u64,
    unseen_errors: usize,
}

impl Activity {
    /// Records something, at `at`. The same message as the newest entry bumps its count and
    /// time instead of adding a line. Returns the entry's id.
    pub fn push(
        &mut self,
        level: Level,
        summary: String,
        detail: Option<String>,
        at: DateTime<Local>,
    ) -> u64 {
        if level == Level::Error {
            self.unseen_errors += 1;
        }
        if let Some(last) = self.entries.last_mut()
            && last.level == level
            && last.summary == summary
            && last.detail == detail
        {
            last.count += 1;
            last.at = at;
            return last.id;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.entries.push(Entry {
            id,
            at,
            level,
            summary,
            detail,
            count: 1,
        });
        if self.entries.len() > LIMIT {
            self.entries.remove(0);
        }
        id
    }

    /// Records `failure` as an error.
    pub fn push_failure(&mut self, failure: Failure, at: DateTime<Local>) -> u64 {
        self.push(Level::Error, failure.summary, failure.detail, at)
    }

    /// Records each line of nimbus-core's warnings, at its own level.
    pub fn extend_core_warnings(
        &mut self,
        warnings: impl IntoIterator<Item = String>,
        at: DateTime<Local>,
    ) {
        for line in warnings {
            let (level, text) = parse_core_warning(&line);
            self.push(level, text, None, at);
        }
    }

    /// Errors recorded since the user last looked at the history, for the panel's badge.
    pub fn unseen_errors(&self) -> usize {
        self.unseen_errors
    }

    /// The user looked at the history.
    pub fn mark_seen(&mut self) {
        self.unseen_errors = 0;
    }

    /// Empties the history.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.unseen_errors = 0;
    }

    /// Newest first, the order the panel lists them in.
    pub fn newest_first(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().rev()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
#[path = "tests/activity.rs"]
mod tests;
