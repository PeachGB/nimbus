//! Notice data shared by Transfers & activity: a plain-language failure, a severity level, and
//! the parser that turns nimbus-core's warning lines into that level and text.

/// Something that went wrong, said in two parts: a plain-language summary of what the user
/// tried that didn't work, written by the GUI (which knows what the user was doing), and the
/// underlying error, kept as a detail for anyone who needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub summary: String,
    pub detail: Option<String>,
    /// Whether nimbus-core refused this action as a stale vault registration. A browser tab
    /// uses this to return to My vaults instead of showing the replacement vault's contents.
    pub stale: bool,
}

impl Failure {
    /// A failure that needs no underlying error detail, e.g. a check that ran out of time.
    pub fn plain(summary: impl Into<String>) -> Self {
        Failure {
            summary: summary.into(),
            detail: None,
            stale: false,
        }
    }

    /// This failure with `detail` shown under the summary.
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// A failure to do `summary`, caused by `error` (its whole chain goes in the detail).
    pub fn new(summary: impl Into<String>, error: &anyhow::Error) -> Self {
        Failure::plain(summary).with_detail(format!("{error:#}"))
    }

    /// A failure to do `summary`; if nimbus-core refused it because the vault registration was
    /// forgotten or replaced since the action was planned, say so plainly instead.
    pub fn operation(summary: impl Into<String>, error: &anyhow::Error) -> Self {
        if nimbus_core::app::is_stale_registration(error) {
            Self::stale("Didn't change anything", error)
        } else {
            Self::new(summary, error)
        }
    }

    /// The plain-language refusal for a stale registration, naming the vault from the core
    /// error. `lead` says what the user was doing, so a queued change and a folder listing
    /// each read naturally: `"Didn't change anything"` or
    /// `"This folder couldn't be loaded"`.
    pub fn stale(lead: impl Into<String>, error: &anyhow::Error) -> Self {
        let name = nimbus_core::app::stale_registration_name(error)
            .unwrap_or("this vault")
            .to_owned();
        let mut failure = Self::plain(format!(
            "{}: “{name}” was removed or replaced.",
            lead.into()
        ))
        .with_detail(format!("{error:#}"));
        failure.stale = true;
        failure
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warning,
    Error,
}

/// Turns a line from nimbus-core's `App::take_warnings` into a level and the text to show.
/// The core marks its lines `WARNING: ` or `NOTE: ` for the CLI's terminal output; here the
/// level is the entry's colour, so the marker comes off.
pub fn parse_core_warning(line: &str) -> (Level, String) {
    if let Some(rest) = line.strip_prefix("WARNING:") {
        (Level::Warning, rest.trim_start().to_string())
    } else if let Some(rest) = line.strip_prefix("NOTE:") {
        (Level::Info, rest.trim_start().to_string())
    } else {
        (Level::Warning, line.to_string())
    }
}

#[cfg(test)]
#[path = "tests/notice.rs"]
mod tests;
