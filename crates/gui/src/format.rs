//! Turns raw sizes and timestamps into the short labels a cloud drive shows next to each file,
//! so the file list reads naturally for people who never think in bytes or UTC.

use chrono::{DateTime, Datelike, Local, Utc};

/// Units after plain bytes, each 1024 times the previous one. Sizes past the last unit stay in
/// it (e.g. "2048 TB") rather than inventing a label nobody recognises.
const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];

/// A file size as a short, human-readable label: "0 bytes", "1 byte", "999 bytes", "1.5 KB",
/// "12 KB", "5 MB".
///
/// Units are 1024-based, as file managers commonly show them. Below 10 of a unit the value is
/// rounded to the nearest tenth with a trailing ".0" dropped ("5 MB", not "5.0 MB"); from 10 up
/// it is rounded to the nearest whole number, since a decimal there is noise. The unit is chosen
/// after rounding: if the rounded value would read 1024 or more, the next unit is used instead,
/// so a size just under 1 MB shows as "1 MB", never "1024 KB".
pub fn size_label(bytes: u64) -> String {
    match bytes {
        0 => return "0 bytes".to_string(),
        1 => return "1 byte".to_string(),
        2..1024 => return format!("{bytes} bytes"),
        _ => {}
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    loop {
        let shown = round_for_display(value);
        if shown < 1024.0 || unit == UNITS.len() - 1 {
            return format!("{} {}", number_label(shown), UNITS[unit]);
        }
        value /= 1024.0;
        unit += 1;
    }
}

/// Rounds `value` to the precision [`size_label`] shows it at: tenths below 10, whole numbers
/// from 10 up. A value that rounds up to 10 (e.g. 9.96) is then shown whole, as "10".
fn round_for_display(value: f64) -> f64 {
    let tenths = (value * 10.0).round() / 10.0;
    if tenths < 10.0 { tenths } else { value.round() }
}

/// Prints an already rounded value with at most one decimal, dropping a trailing ".0".
fn number_label(value: f64) -> String {
    let text = format!("{value:.1}");
    match text.strip_suffix(".0") {
        Some(whole) => whole.to_string(),
        None => text,
    }
}

/// When a file was last modified, phrased the way a cloud drive does: just the time ("14:32")
/// for today, the month and day ("Dec 14") for earlier this year, and the full date
/// ("Dec 14, 2025") otherwise.
///
/// `modified` is converted to local time before comparing, so "today" means the user's
/// calendar day, not UTC's. `now` is a parameter so tests (and callers rendering many rows) get
/// one consistent reference point; see [`modified_label_now`] for the everyday call.
pub fn modified_label(modified: DateTime<Utc>, now: DateTime<Local>) -> String {
    let local = modified.with_timezone(&Local);
    if local.date_naive() == now.date_naive() {
        local.format("%H:%M").to_string()
    } else if local.year() == now.year() {
        local.format("%b %-d").to_string()
    } else {
        local.format("%b %-d, %Y").to_string()
    }
}

/// [`modified_label`] against the current local time, for rendering a single label.
pub fn modified_label_now(modified: DateTime<Utc>) -> String {
    modified_label(modified, Local::now())
}

#[cfg(test)]
#[path = "tests/format.rs"]
mod tests;
