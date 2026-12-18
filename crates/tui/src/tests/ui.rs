use super::*;

#[test]
fn wrap_indented_keeps_short_text_on_one_line() {
    assert_eq!(wrap_indented("hello there", 0, 40), vec!["hello there"]);
}

#[test]
fn wrap_indented_breaks_at_word_boundaries() {
    let lines = wrap_indented("one two three four", 0, 9);
    assert_eq!(lines, vec!["one two", "three", "four"]);
}

#[test]
fn wrap_indented_prefixes_every_line_with_the_indent() {
    let lines = wrap_indented("one two three", 2, 9);
    assert!(lines.iter().all(|line| line.starts_with("  ")));
    assert!(lines.len() > 1);
}

#[test]
fn wrap_indented_breaks_a_word_too_long_to_fit() {
    // An unbroken path in an error message must not overflow the line it's on.
    let lines = wrap_indented("Object not found: aaaaaaaaaaaaaaaaaaaaaaaa", 0, 10);
    assert!(
        lines.iter().all(|line| line.chars().count() <= 10),
        "over-long line in {lines:?}"
    );
    // and nothing is dropped in the process
    let rejoined: String = lines.concat().chars().filter(|c| *c != ' ').collect();
    assert!(rejoined.contains(&"a".repeat(24)));
}

#[test]
fn wrap_indented_respects_the_indent_when_breaking_a_long_word() {
    let lines = wrap_indented(&"b".repeat(30), 4, 12);
    assert!(
        lines.iter().all(|line| line.chars().count() <= 12),
        "over-long line in {lines:?}"
    );
}

#[test]
fn wrap_indented_survives_a_zero_width() {
    // The layout can hand us a zero-width area mid-resize; this must not panic or hang.
    assert!(!wrap_indented("anything at all", 0, 0).is_empty());
}

// --- background job progress formatting ---

use nimbus_core::queue::JobProgress;
use std::path::PathBuf;

fn progress(
    current: Option<&str>,
    bytes: Option<(u64, u64)>,
    files: Option<(u64, u64)>,
) -> JobProgress {
    JobProgress {
        operations_total: 1,
        operations_done: 0,
        total_files: files.map(|(_, total)| total),
        total_bytes: bytes.map(|(_, total)| total),
        files_done: files.map(|(done, _)| done).unwrap_or(0),
        bytes_done: bytes.map(|(done, _)| done).unwrap_or(0),
        current_file: current.map(PathBuf::from),
        current_file_size: None,
        current_file_bytes: 0,
    }
}

#[test]
fn progress_bar_is_fixed_width_and_safe_at_zero_width() {
    assert_eq!(progress_bar(Some(0.5), 0), "");
    assert_eq!(progress_bar(None, 0), "");
    assert_eq!(progress_bar(Some(0.0), 4), "░░░░");
    assert_eq!(progress_bar(Some(1.0), 4), "████");
    assert_eq!(progress_bar(Some(0.5), 4), "██░░");
    assert_eq!(progress_bar(None, 4), "░░░░");
    assert_eq!(progress_bar(Some(2.0), 4), "████");
    assert_eq!(progress_bar(Some(-1.0), 4), "░░░░");
    // Every bar has exactly the requested number of cells, even when the fraction rounds.
    for width in 0..40 {
        assert_eq!(progress_bar(Some(0.37), width).chars().count(), width);
    }
}

#[test]
fn job_progress_text_shows_bar_percentage_file_and_queue() {
    let known = progress(Some("docs/a.txt"), Some((5, 10)), Some((1, 2)));
    let text = job_progress_text(&known, 2, false, 80);
    assert!(text.contains("██████████░░░░░░░░░░"), "{text}");
    assert!(text.contains("50%"), "{text}");
    assert!(text.contains("docs/a.txt"), "{text}");
    assert!(text.contains("2 queued"), "{text}");
    assert!(text.chars().count() <= 80, "{text:?}");
    assert!(!text.contains("cancelling"), "{text}");
}

#[test]
fn job_progress_text_falls_back_to_file_count_and_says_cancelling_when_asked() {
    let unknown = progress(Some("a.bin"), None, Some((0, 2)));
    let text = job_progress_text(&unknown, 0, false, 80);
    assert!(text.contains("0%"), "{text}");
    assert!(!text.contains("working"), "{text}");
    assert!(text.contains("a.bin"), "{text}");
    assert!(!text.contains("queued"), "{text}");

    let cancelling = job_progress_text(&unknown, 1, true, 80);
    assert!(cancelling.contains("cancelling"), "{cancelling}");
    assert!(cancelling.contains("1 queued"), "{cancelling}");
}

#[test]
fn job_progress_text_never_overflows_or_panics_on_narrow_widths() {
    let progress = progress(
        Some("a-very-long-directory-name/file-with-a-long-name.txt"),
        Some((1, 3)),
        Some((1, 2)),
    );
    for width in [0, 1, 2, 3, 4, 7, 8, 12, 20, 30] {
        let text = job_progress_text(&progress, 4, false, width);
        assert!(
            text.chars().count() <= width,
            "width {width}: {text:?} is too wide"
        );
    }
    assert_eq!(job_progress_text(&progress, 4, true, 0), "");
}

#[test]
fn job_progress_text_without_totals_says_working_once() {
    let no_totals = JobProgress::default();
    let text = job_progress_text(&no_totals, 0, false, 80);
    assert!(text.contains("working"), "{text}");
    assert!(!text.contains("— working"), "{text}");
    assert_eq!(text.matches("working").count(), 1, "{text}");
    let cancelling = job_progress_text(&no_totals, 0, true, 80);
    assert!(cancelling.contains("cancelling"), "{cancelling}");
    assert!(!cancelling.contains("100%"), "{cancelling}");
}
