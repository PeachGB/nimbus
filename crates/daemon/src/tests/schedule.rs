use super::*;
use chrono::TimeZone;

/// A local datetime built from explicit components, avoiding any test dependence on the host
/// timezone or on DST (the dates chosen are midwinter/midsummer afternoons, not transition
/// days).
fn local(year: i32, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> DateTime<Local> {
    Local
        .with_ymd_and_hms(year, month, day, hour, minute, second)
        .single()
        .expect("unambiguous local time")
}

#[test]
fn a_five_field_schedule_parses_and_computes_the_next_occurrence() {
    let schedule = Schedule::parse("0 3 * * *").unwrap();
    assert_eq!(schedule.expression(), "0 3 * * *");

    // Before 03:00 on the same day.
    let next = schedule.next_after(&local(2026, 1, 15, 2, 0, 0)).unwrap();
    assert_eq!(next, local(2026, 1, 15, 3, 0, 0));

    // After 03:00, so the next is tomorrow.
    let next = schedule.next_after(&local(2026, 1, 15, 4, 0, 0)).unwrap();
    assert_eq!(next, local(2026, 1, 16, 3, 0, 0));
}

#[test]
fn the_next_occurrence_is_strictly_after_the_given_time() {
    let schedule = Schedule::parse("0 3 * * *").unwrap();

    let next = schedule.next_after(&local(2026, 1, 15, 3, 0, 0)).unwrap();
    assert_eq!(next, local(2026, 1, 16, 3, 0, 0));

    let every_fifteen = Schedule::parse("*/15 * * * *").unwrap();
    assert_eq!(
        every_fifteen
            .next_after(&local(2026, 1, 15, 3, 0, 0))
            .unwrap(),
        local(2026, 1, 15, 3, 15, 0)
    );
    assert_eq!(
        every_fifteen
            .next_after(&local(2026, 1, 15, 3, 14, 59))
            .unwrap(),
        local(2026, 1, 15, 3, 15, 0)
    );
}

#[test]
fn midnight_rolls_over_the_day() {
    let schedule = Schedule::parse("0 0 * * *").unwrap();
    let next = schedule
        .next_after(&local(2026, 12, 31, 23, 59, 59))
        .unwrap();
    assert_eq!(next, local(2027, 1, 1, 0, 0, 0));
}

#[test]
fn weekday_and_month_names_and_ranges_work() {
    // 2026-01-15 is a Thursday; the next Monday 03:00 is 19 January.
    let mondays = Schedule::parse("0 3 * * MON").unwrap();
    let next = mondays.next_after(&local(2026, 1, 15, 12, 0, 0)).unwrap();
    assert_eq!(next, local(2026, 1, 19, 3, 0, 0));

    let workdays = Schedule::parse("30 2 1-5 * *").unwrap();
    let next = workdays.next_after(&local(2026, 1, 3, 12, 0, 0)).unwrap();
    assert_eq!(next, local(2026, 1, 4, 2, 30, 0));
}

#[test]
fn a_six_field_schedule_with_seconds_is_rejected_with_a_plain_message() {
    let error = Schedule::parse("* * * * * *").unwrap_err();
    let message = format!("{error:#}");
    assert!(
        message.contains("5-field") || message.contains("5 fields"),
        "{message}"
    );
    assert!(!message.contains("CronError"), "{message}");
    assert!(!message.contains("InvalidPattern"), "{message}");
}

#[test]
fn an_empty_schedule_is_rejected() {
    for raw in ["", "   "] {
        let error = Schedule::parse(raw).unwrap_err();
        assert!(
            format!("{error:#}").contains("schedule is empty"),
            "{error:#}"
        );
    }
}

#[test]
fn an_invalid_cron_field_names_the_problem_in_plain_language() {
    for (raw, expected) in [
        ("60 * * * *", "invalid minute field: number out of bounds"),
        ("0 25 * * *", "invalid hour field: number out of bounds"),
        (
            "0 0 32 * *",
            "invalid day-of-month field: number out of bounds",
        ),
        ("0 0 1 13 *", "invalid month field: number out of bounds"),
        (
            "0 0 1 1 8",
            "invalid day-of-week field: number out of bounds",
        ),
    ] {
        let error = Schedule::parse(raw).unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("5-field cron schedule"),
            "{raw}: {message}"
        );
        assert!(message.contains(expected), "{raw}: {message}");
        assert!(!message.contains("CronError"), "{raw}: {message}");
        assert!(!message.contains("ComponentError"), "{raw}: {message}");
        assert!(!message.contains("InvalidPattern"), "{raw}: {message}");
    }
}

#[test]
fn an_illegal_character_names_the_field_without_the_crate_name() {
    let error = Schedule::parse("0 3 * * $").unwrap_err();
    let message = format!("{error:#}");
    assert!(
        message.contains("invalid day-of-week field: contains illegal character"),
        "{message}"
    );
    assert!(!message.contains("CronPattern"), "{message}");
}

#[test]
fn a_schedule_that_never_matches_is_rejected() {
    let error = Schedule::parse("0 0 30 2 *").unwrap_err();
    let message = format!("{error:#}");
    assert!(message.contains("never matches"), "{message}");
}
