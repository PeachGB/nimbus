use super::*;
use chrono::TimeZone;

fn at(second: u32) -> DateTime<Local> {
    Local.with_ymd_and_hms(2026, 1, 2, 3, 4, second).unwrap()
}

fn summaries(activity: &Activity) -> Vec<(&str, u32)> {
    activity
        .newest_first()
        .map(|e| (e.summary.as_str(), e.count))
        .collect()
}

#[test]
fn entries_are_listed_newest_first() {
    let mut activity = Activity::default();
    activity.push(Level::Info, "one".into(), None, at(1));
    activity.push(Level::Warning, "two".into(), None, at(2));
    assert_eq!(summaries(&activity), [("two", 1), ("one", 1)]);
    assert_eq!(activity.len(), 2);
}

#[test]
fn the_same_message_in_a_row_is_counted_not_repeated() {
    let mut activity = Activity::default();
    let first = activity.push(Level::Error, "broken".into(), Some("why".into()), at(1));
    let again = activity.push(Level::Error, "broken".into(), Some("why".into()), at(5));
    assert_eq!(first, again);
    assert_eq!(summaries(&activity), [("broken", 2)]);
    assert_eq!(activity.newest_first().next().unwrap().at, at(5));
    // Something else in between starts a new line.
    activity.push(Level::Info, "other".into(), None, at(6));
    activity.push(Level::Error, "broken".into(), Some("why".into()), at(7));
    assert_eq!(
        summaries(&activity),
        [("broken", 1), ("other", 1), ("broken", 2)]
    );
}

#[test]
fn errors_count_towards_the_badge_until_seen() {
    let mut activity = Activity::default();
    activity.push(Level::Warning, "w".into(), None, at(1));
    activity.push_failure(
        Failure {
            summary: "Couldn't open the vault “v”.".into(),
            detail: None,
            stale: false,
        },
        at(2),
    );
    activity.push(Level::Error, "e".into(), None, at(3));
    assert_eq!(activity.unseen_errors(), 2);
    activity.mark_seen();
    assert_eq!(activity.unseen_errors(), 0);
    assert_eq!(activity.len(), 3, "seeing them doesn't remove them");
}

#[test]
fn core_warnings_keep_their_level_without_the_marker() {
    let mut activity = Activity::default();
    activity.extend_core_warnings(
        [
            "WARNING: key file is readable".to_string(),
            "NOTE: fyi".to_string(),
        ],
        at(1),
    );
    let levels: Vec<(Level, &str)> = activity
        .newest_first()
        .map(|e| (e.level, e.summary.as_str()))
        .collect();
    assert_eq!(
        levels,
        [
            (Level::Info, "fyi"),
            (Level::Warning, "key file is readable")
        ]
    );
}

#[test]
fn the_history_is_capped_dropping_the_oldest() {
    let mut activity = Activity::default();
    for n in 0..(LIMIT + 3) {
        activity.push(Level::Info, format!("n{n}"), None, at(0));
    }
    assert_eq!(activity.len(), LIMIT);
    assert_eq!(activity.newest_first().last().unwrap().summary, "n3");
}

#[test]
fn clear_empties_it_and_the_badge() {
    let mut activity = Activity::default();
    activity.push(Level::Error, "e".into(), None, at(0));
    activity.clear();
    assert!(activity.is_empty());
    assert_eq!(activity.unseen_errors(), 0);
}
