//! Cron schedules for daemon `[[jobs]]`.
//!
//! Schedules use standard **5-field** cron syntax — `minute hour day-of-month month
//! day-of-week` — parsed with [`croner`]. The optional seconds and year fields croner also
//! understands are deliberately refused: a job's schedule is the same thing a user would put
//! in `crontab` or a systemd timer, and accepting `* * * * * *` would quietly mean "every
//! second" to whoever wrote it. The smallest interval is once a minute.
//!
//! Times are evaluated in the host's **local time** ([`chrono::Local`]), like cron and systemd
//! timers, so `schedule = "0 3 * * *"` means 3 a.m. where the daemon runs, including DST
//! changes. Croner's DST rules apply: a fixed-time pattern such as `0 3 * * *` runs once on a
//! fall-back repeated hour and at the first valid time after a spring-forward gap; interval
//! patterns follow croner's standard rules. [`Schedule::next_after`] returns a local
//! `DateTime`, which the API serializes as RFC 3339 with the local offset, e.g.
//! `2026-12-16T03:00:00+01:00`.
//!
//! ```toml
//! [[jobs]]
//! name = "nightly-photos"
//! vault = "photos"
//! remote = "/etc/nimbus/backup-origin.toml"
//! direction = "push"
//! schedule = "0 3 * * *"     # every day at 03:00 local time
//! ```

use anyhow::{Result, anyhow};
use chrono::{DateTime, Local};
use croner::{Cron, CronError, parser::CronParser};

/// A parsed 5-field cron expression, evaluated in the host's local time.
///
/// Construct it with [`Schedule::parse`] and ask for the next firing with
/// [`Schedule::next_after`]. Cloning is cheap enough for the scheduler task to keep its own
/// copy, and the parsed expression is immutable once built.
#[derive(Debug, Clone)]
pub struct Schedule {
    /// The configured text, kept as written for logging and `GET /jobs`.
    expression: String,
    /// The parsed 5-field pattern. Croner's `Cron` is immutable and cloneable.
    cron: Cron,
}

impl Schedule {
    /// Parses a 5-field cron expression, rejecting anything croner accepts beyond standard
    /// cron (seconds or year fields) and patterns that can never match a real date.
    ///
    /// The returned error is plain language and suitable to put straight into a startup
    /// error: it never uses croner's `Debug` output or echoes a config secret (a schedule
    /// isn't one) beyond the offending expression the operator typed.
    ///
    /// Example: `Schedule::parse("0 3 * * *")` gives a daily 03:00 local schedule, and
    /// `Schedule::parse("60 * * * *")` fails with `invalid minute field: number out of bounds.`
    /// (the field name is looked up so the operator knows which of the five fields to fix).
    pub fn parse(expression: &str) -> Result<Self> {
        if expression.trim().is_empty() {
            return Err(anyhow!("the schedule is empty"));
        }
        // Disallowing both optional croner fields leaves exactly the five standard fields:
        // minute, hour, day-of-month, month, day-of-week.
        let parser = CronParser::builder()
            .seconds(croner::parser::Seconds::Disallowed)
            .year(croner::parser::Year::Disallowed)
            .build();
        let cron = parser.parse(expression).map_err(|error| {
            anyhow!(
                "not a valid 5-field cron schedule (minute hour day-of-month month \
                 day-of-week): {}",
                describe_parse_error(&parser, expression, error)
            )
        })?;

        // A syntactically valid pattern can still name a date that never exists (30 February,
        // say). Searching from now catches that at startup instead of leaving a job that never
        // runs or fails the first time its next run is computed.
        if cron.find_next_occurrence(&Local::now(), false).is_err() {
            return Err(anyhow!("the schedule never matches a real date"));
        }

        Ok(Schedule {
            expression: expression.to_string(),
            cron,
        })
    }

    /// Returns the configured expression as written, for logs and `GET /jobs`.
    pub fn expression(&self) -> &str {
        &self.expression
    }

    /// The next scheduled time strictly after `after`, in local time.
    ///
    /// `None` only if croner cannot find a matching time within its search limit (a pattern
    /// that passed [`Schedule::parse`] always has one in practice).
    pub fn next_after(&self, after: &DateTime<Local>) -> Option<DateTime<Local>> {
        self.cron.find_next_occurrence(after, false).ok()
    }
}

/// The five standard cron fields, in the order they appear in an expression.
const FIELD_NAMES: [&str; 5] = ["minute", "hour", "day-of-month", "month", "day-of-week"];

/// Describes a croner parse error in plain language, naming which of the five fields failed.
///
/// Croner parses the fields in order but its error doesn't say which one it was on, so after a
/// failed parse we probe each field alone in an otherwise-wildcard pattern to locate the
/// culprit. The raw field text is deliberately not echoed (the same reason config parse errors
/// don't quote values). If the shape of the expression is wrong (not five fields, or a
/// nickname) the probe is skipped and croner's own explanation is used.
fn describe_parse_error(parser: &CronParser, expression: &str, error: CronError) -> String {
    let fields: Vec<&str> = expression.split_whitespace().collect();
    if fields.len() == 5 {
        for (index, field) in fields.iter().enumerate() {
            let mut probe = ["*"; 5];
            probe[index] = field;
            if let Err(field_error) = parser.parse(&probe.join(" ")) {
                return format!(
                    "invalid {} field: {}",
                    FIELD_NAMES[index],
                    plain_cron_error(field_error)
                );
            }
        }
    }
    plain_cron_error(error)
}

/// Turns croner's error into a sentence fragment, without its internal enum prefixes.
fn plain_cron_error(error: CronError) -> String {
    match error {
        CronError::EmptyPattern => "the schedule is empty".to_string(),
        CronError::InvalidDate => "the schedule names a date that does not exist".to_string(),
        CronError::InvalidTime => "the schedule names a time that does not exist".to_string(),
        CronError::TimeSearchLimitExceeded => "the schedule never matches a real date".to_string(),
        CronError::InvalidPattern(message) | CronError::ComponentError(message) => {
            lowercase_first(&message)
        }
        CronError::IllegalCharacters(message) => {
            lowercase_first(message.strip_prefix("CronPattern ").unwrap_or(&message))
        }
    }
}

/// Lowercases the first character so croner's "Number out of bounds." reads as a sentence
/// fragment after `invalid minute field: `.
fn lowercase_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
#[path = "tests/schedule.rs"]
mod tests;
