//! Command-line arguments for `nimbus-gui`.
//!
//! The desktop entry launches the app with `%F`, so the window may be given a folder to open;
//! the same works from a terminal (`nimbus-gui ~/Documents`). This module only reads the
//! arguments and says what was ignored; resolving the folder inside the `LOCAL` vault happens
//! in [`crate::session::Session::start`], through `nimbus-core`, so no vault logic lives here.

use std::ffi::OsString;
use std::path::PathBuf;

/// What the command line asked the window to open.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Args {
    /// The folder to open in the `LOCAL` vault, if one was named.
    pub directory: Option<PathBuf>,
    /// Plain-language note about arguments that were ignored, for Transfers & activity.
    pub notice: Option<String>,
}

impl Args {
    /// Reads the arguments after the program name.
    ///
    /// The first argument is the folder to open. Extra arguments are ignored rather than
    /// refusing to start (a desktop may pass several selected paths through `%F`), and the
    /// note explains that in plain words. An empty first argument means none was given.
    pub fn parse(args: impl IntoIterator<Item = OsString>) -> Self {
        let mut args = args.into_iter();
        let first = args.next().filter(|argument| !argument.is_empty());
        let mut parsed = Args {
            directory: first.map(PathBuf::from),
            notice: None,
        };
        if parsed.directory.is_some() && args.next().is_some() {
            parsed.notice = Some(String::from(
                "Nimbus can only open one folder at startup, so the extra arguments were ignored.",
            ));
        }
        parsed
    }
}

#[cfg(test)]
#[path = "tests/startup.rs"]
mod tests;
