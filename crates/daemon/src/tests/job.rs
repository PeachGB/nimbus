use super::*;
use chrono::TimeZone;
use nimbus_vault::{
    object::ObjectId,
    vault::{SyncConflict, SyncReport},
};

fn local(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> DateTime<Local> {
    Local
        .with_ymd_and_hms(year, month, day, hour, minute, 0)
        .single()
        .expect("unambiguous local time")
}

fn status(name: &str) -> JobStatus {
    JobStatus::new(
        name.to_string(),
        "photos".to_string(),
        Direction::Push,
        "0 3 * * *".to_string(),
        false,
        Some(local(2026, 12, 16, 3, 0)),
    )
}

#[test]
fn a_report_counts_copies_and_keeps_conflict_details() {
    let report = SyncReport {
        copied: vec![ObjectId::from("a.txt"), ObjectId::from("dir")],
        unchanged: 5,
        conflicts: vec![
            SyncConflict {
                id: ObjectId::from("notes.txt"),
                reason: "newer at the destination".to_string(),
                can_force: true,
            },
            SyncConflict {
                id: ObjectId::from("link"),
                reason: "leaves the vault".to_string(),
                can_force: false,
            },
        ],
    };

    let view: JobReport = report.into();

    assert_eq!(view.copied, 2);
    assert_eq!(view.unchanged, 5);
    assert_eq!(view.conflicts.len(), 2);
    assert_eq!(view.conflicts[0].id, "notes.txt");
    assert_eq!(view.conflicts[0].reason, "newer at the destination");
    assert!(view.conflicts[0].can_force);
    assert_eq!(view.conflicts[1].id, "link");
    assert!(!view.conflicts[1].can_force);
}

#[test]
fn a_second_start_while_running_is_refused_and_recorded_as_a_skip() {
    let board = JobBoard::default();
    let index = board.register(status("nightly"));
    assert_eq!(index, 0);

    assert!(board.try_begin_run(index, local(2026, 12, 16, 3, 0)));
    assert!(!board.try_begin_run(index, local(2026, 12, 16, 3, 1)));

    board.record_skip(index);
    board.record_skip(index);

    let snapshot = board.snapshot();
    assert_eq!(snapshot.len(), 1);
    assert!(snapshot[0].running);
    assert_eq!(snapshot[0].state, JobState::Running);
    assert_eq!(snapshot[0].skipped_runs, 2);
}

#[test]
fn a_failed_run_stays_failed_until_the_next_run_starts_and_success_clears_it() {
    let board = JobBoard::default();
    let index = board.register(status("nightly"));

    assert!(board.try_begin_run(index, local(2026, 12, 16, 3, 0)));
    board.finish_failure(
        index,
        "origin down".to_string(),
        local(2026, 12, 16, 3, 1),
        1000,
    );
    let failed = board.snapshot().remove(0);
    assert_eq!(failed.state, JobState::Failed);
    assert!(!failed.running);
    assert_eq!(failed.error.as_deref(), Some("origin down"));
    assert!(failed.report.is_none());

    // The next run starts, clears the stale error, and then succeeds.
    assert!(board.try_begin_run(index, local(2026, 12, 17, 3, 0)));
    let running = board.snapshot().remove(0);
    assert_eq!(running.state, JobState::Running);
    assert!(running.running);
    assert_eq!(running.error, None);
    assert_eq!(running.last_started, Some(local(2026, 12, 17, 3, 0)));
    assert_eq!(running.last_finished, None);

    let report = JobReport {
        copied: 1,
        unchanged: 3,
        conflicts: Vec::new(),
    };
    board.finish_success(index, report.clone(), local(2026, 12, 17, 3, 1), 250);
    let succeeded = board.snapshot().remove(0);
    assert_eq!(succeeded.state, JobState::Scheduled);
    assert!(!succeeded.running);
    assert_eq!(succeeded.error, None);
    assert_eq!(succeeded.report, Some(report));
    assert_eq!(succeeded.duration_ms, Some(250));
}

#[test]
fn cancelling_a_run_before_any_attempt_returns_the_job_to_scheduled() {
    let board = JobBoard::default();
    let index = board.register(status("nightly"));
    assert!(board.try_begin_run(index, local(2026, 12, 16, 3, 0)));

    board.cancel_run(index);

    let status = board.snapshot().remove(0);
    assert_eq!(status.state, JobState::Scheduled);
    assert!(!status.running);
    assert_eq!(status.last_started, None);
    assert_eq!(status.error, None);
    assert!(status.report.is_none());
}

#[test]
fn the_board_snapshot_serializes_to_the_documented_json_shape() {
    let board = JobBoard::default();
    let index = board.register(status("nightly-photos"));
    assert!(board.try_begin_run(index, local(2026, 12, 15, 3, 0)));
    board.finish_success(
        index,
        JobReport {
            copied: 2,
            unchanged: 17,
            conflicts: vec![JobConflict {
                id: "notes.txt".to_string(),
                reason: "newer at the destination".to_string(),
                can_force: true,
            }],
        },
        local(2026, 12, 15, 3, 0),
        1042,
    );

    let json = serde_json::to_value(board.snapshot()).unwrap();
    let job = &json[0];

    assert_eq!(job["name"], "nightly-photos");
    assert_eq!(job["vault"], "photos");
    assert_eq!(job["direction"], "push");
    assert_eq!(job["schedule"], "0 3 * * *");
    assert_eq!(job["force"], false);
    assert_eq!(job["state"], "scheduled");
    assert_eq!(job["running"], false);
    assert_eq!(job["skipped_runs"], 0);
    assert!(
        job["next_run"]
            .as_str()
            .unwrap()
            .contains("2026-12-16T03:00:00")
    );
    assert!(
        job["last_started"]
            .as_str()
            .unwrap()
            .contains("2026-12-15T03:00:00")
    );
    assert!(
        job["last_finished"]
            .as_str()
            .unwrap()
            .contains("2026-12-15T03:00:00")
    );
    assert_eq!(job["duration_ms"], 1042);
    assert!(job["error"].is_null());
    assert_eq!(job["report"]["copied"], 2);
    assert_eq!(job["report"]["unchanged"], 17);
    assert_eq!(job["report"]["conflicts"][0]["id"], "notes.txt");
    assert_eq!(
        job["report"]["conflicts"][0]["reason"],
        "newer at the destination"
    );
    assert_eq!(job["report"]["conflicts"][0]["can_force"], true);
}

#[test]
fn a_report_from_a_run_that_has_not_happened_stays_null() {
    let board = JobBoard::default();
    board.register(status("nightly"));
    let json = serde_json::to_value(board.snapshot()).unwrap();
    let job = &json[0];

    assert_eq!(job["state"], "scheduled");
    assert!(job["last_started"].is_null());
    assert!(job["last_finished"].is_null());
    assert!(job["duration_ms"].is_null());
    assert!(job["error"].is_null());
    assert!(job["report"].is_null());
}
