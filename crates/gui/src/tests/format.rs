use super::*;
use chrono::{NaiveDate, TimeZone};

const KB: u64 = 1024;
const MB: u64 = 1024 * KB;
const GB: u64 = 1024 * MB;
const TB: u64 = 1024 * GB;

#[test]
fn size_label_spells_out_small_sizes_in_bytes() {
    assert_eq!(size_label(0), "0 bytes");
    assert_eq!(size_label(1), "1 byte");
    assert_eq!(size_label(2), "2 bytes");
    assert_eq!(size_label(999), "999 bytes");
    assert_eq!(size_label(1023), "1023 bytes");
}

#[test]
fn size_label_keeps_one_decimal_below_ten_units() {
    assert_eq!(size_label(KB), "1 KB");
    assert_eq!(size_label(1536), "1.5 KB");
    assert_eq!(size_label(5 * MB), "5 MB");
    assert_eq!(size_label(2 * GB + GB / 4), "2.3 GB");
    assert_eq!(size_label(3 * TB), "3 TB");
}

#[test]
fn size_label_drops_the_decimal_from_ten_units_up() {
    // 12.4 KB
    assert_eq!(size_label(12 * KB + 410), "12 KB");
    assert_eq!(size_label(10 * KB), "10 KB");
    assert_eq!(size_label(500 * MB), "500 MB");
    // 9.96 KB rounds to 10.0 at one decimal, so it is shown whole.
    assert_eq!(size_label(10199), "10 KB");
}

#[test]
fn size_label_rolls_over_instead_of_showing_1024_of_a_unit() {
    assert_eq!(size_label(MB - 1), "1 MB");
    assert_eq!(size_label(1023 * KB + 600), "1 MB");
    assert_eq!(size_label(GB - 1), "1 GB");
    assert_eq!(size_label(1023 * KB), "1023 KB");
}

#[test]
fn size_label_stays_in_terabytes_past_the_last_unit() {
    assert_eq!(size_label(2048 * TB), "2048 TB");
    assert!(size_label(u64::MAX).ends_with(" TB"));
}

/// A local wall-clock time, converted to the UTC instant the label function receives. Built from
/// local fields so the tests hold in any timezone the machine happens to be in.
fn local(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> DateTime<Local> {
    let naive = NaiveDate::from_ymd_opt(year, month, day)
        .unwrap()
        .and_hms_opt(hour, minute, 0)
        .unwrap();
    Local
        .from_local_datetime(&naive)
        .earliest()
        .expect("test times avoid DST gaps")
}

fn now() -> DateTime<Local> {
    local(2026, 12, 14, 15, 0)
}

#[test]
fn modified_label_shows_the_time_for_today() {
    let modified = local(2026, 12, 14, 14, 32).with_timezone(&Utc);
    assert_eq!(modified_label(modified, now()), "14:32");
    let early = local(2026, 12, 14, 0, 5).with_timezone(&Utc);
    assert_eq!(modified_label(early, now()), "00:05");
}

#[test]
fn modified_label_shows_month_and_day_earlier_this_year() {
    let yesterday = local(2026, 12, 13, 23, 59).with_timezone(&Utc);
    assert_eq!(modified_label(yesterday, now()), "Dec 13");
    let march = local(2026, 3, 2, 9, 0).with_timezone(&Utc);
    assert_eq!(modified_label(march, now()), "Mar 2");
}

#[test]
fn modified_label_adds_the_year_for_other_years() {
    let last_year = local(2025, 12, 14, 14, 32).with_timezone(&Utc);
    assert_eq!(modified_label(last_year, now()), "Dec 14, 2025");
    let next_year = local(2027, 1, 1, 10, 0).with_timezone(&Utc);
    assert_eq!(modified_label(next_year, now()), "Jan 1, 2027");
}

#[test]
fn modified_label_now_labels_a_fresh_timestamp_as_a_time() {
    // Just after midnight "now" could tick into the next day; the label is still HH:MM shaped.
    let label = modified_label_now(Utc::now());
    assert_eq!(label.len(), 5, "{label}");
    assert_eq!(label.as_bytes()[2], b':', "{label}");
}
