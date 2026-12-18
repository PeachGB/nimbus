use super::*;
use crate::browser::Location;
use crate::transfer::Op;
use std::path::PathBuf;

fn step(name: &str) -> Step {
    Step {
        op: Op::NewFolder {
            dest: Location::vault_root("v"),
        },
        name: name.to_string(),
        force: false,
    }
}

fn steps(names: &[&str]) -> Vec<Step> {
    names.iter().map(|name| step(name)).collect()
}

fn failure(summary: &str) -> Failure {
    Failure {
        summary: summary.to_string(),
        detail: None,
        stale: false,
    }
}

fn file(path: &str, size: Option<u64>) -> TransferEvent {
    TransferEvent::File {
        path: PathBuf::from(path),
        size,
    }
}

#[test]
fn an_empty_job_is_not_queued() {
    let mut jobs = Jobs::default();
    assert_eq!(jobs.push("Nothing".into(), Vec::new()), None);
    assert!(jobs.is_idle());
    assert!(jobs.running().is_none());
}

#[test]
fn the_first_job_runs_and_later_ones_wait() {
    let mut jobs = Jobs::default();
    let first = jobs.push("First".into(), steps(&["a"])).unwrap();
    let second = jobs.push("Second".into(), steps(&["b"])).unwrap();
    assert_ne!(first, second);
    assert_eq!(jobs.running().map(|j| j.id), Some(first));
    assert_eq!(jobs.waiting(), 1);
    assert!(!jobs.is_idle());
}

#[test]
fn finishing_steps_walks_through_the_job_then_hands_it_back() {
    let mut jobs = Jobs::default();
    let id = jobs.push("Two".into(), steps(&["a", "b"])).unwrap();
    assert_eq!(jobs.running().unwrap().current().unwrap().name, "a");

    assert_eq!(jobs.finish_step(id, Ok(())), Finished::Next);
    assert_eq!(jobs.running().unwrap().current().unwrap().name, "b");

    let Finished::Job(job) = jobs.finish_step(id, Err(failure("b failed"))) else {
        panic!("the last step should finish the job");
    };
    assert_eq!(job.done, 2);
    assert_eq!(job.failures, [failure("b failed")]);
    assert!(jobs.is_idle());
}

#[test]
fn the_next_job_runs_once_the_first_is_done() {
    let mut jobs = Jobs::default();
    let first = jobs.push("First".into(), steps(&["a"])).unwrap();
    let second = jobs.push("Second".into(), steps(&["b"])).unwrap();
    assert!(matches!(jobs.finish_step(first, Ok(())), Finished::Job(_)));
    assert_eq!(jobs.running().map(|j| j.id), Some(second));
    assert_eq!(jobs.waiting(), 0);
}

#[test]
fn a_result_for_a_job_that_is_not_running_is_stale() {
    let mut jobs = Jobs::default();
    assert_eq!(jobs.finish_step(7, Ok(())), Finished::Stale);
    let first = jobs.push("First".into(), steps(&["a"])).unwrap();
    let second = jobs.push("Second".into(), steps(&["b"])).unwrap();
    assert_eq!(jobs.finish_step(second, Ok(())), Finished::Stale);
    assert_eq!(jobs.running().unwrap().done, 0);
    assert!(matches!(jobs.finish_step(first, Ok(())), Finished::Job(_)));
    // A late result for the job that just finished doesn't touch the next one.
    assert_eq!(jobs.finish_step(first, Ok(())), Finished::Stale);
    assert_eq!(jobs.running().unwrap().done, 0);
}

#[test]
fn progress_tracks_the_total_the_current_file_and_bytes_sent() {
    let mut jobs = Jobs::default();
    let id = jobs.push("Upload".into(), steps(&["docs"])).unwrap();
    jobs.progress(
        id,
        TransferEvent::Total {
            files: 2,
            bytes: Some(30),
        },
    );
    jobs.progress(id, file("docs/a.txt", Some(10)));
    jobs.progress(id, TransferEvent::Bytes(4));
    jobs.progress(id, TransferEvent::Bytes(6));
    jobs.progress(id, file("docs/sub/b.txt", Some(20)));
    jobs.progress(id, TransferEvent::Bytes(5));

    let job = jobs.running().unwrap();
    assert_eq!(job.total, Some((2, Some(30))));
    assert_eq!(job.step_files, 2);
    assert_eq!(job.step_sent, 15);
    assert_eq!(
        job.file,
        Some(FileProgress {
            name: "docs/sub/b.txt".to_string(),
            size: Some(20),
            sent: 5,
        })
    );
}

#[test]
fn progress_for_another_job_is_ignored() {
    let mut jobs = Jobs::default();
    let id = jobs.push("Upload".into(), steps(&["a"])).unwrap();
    jobs.progress(id + 1, file("a", Some(1)));
    jobs.progress(id + 1, TransferEvent::Bytes(1));
    let job = jobs.running().unwrap();
    assert_eq!(
        (job.step_files, job.step_sent, job.file.clone()),
        (0, 0, None)
    );
}

#[test]
fn finishing_a_step_resets_its_progress() {
    let mut jobs = Jobs::default();
    let id = jobs.push("Two".into(), steps(&["a", "b"])).unwrap();
    jobs.progress(
        id,
        TransferEvent::Total {
            files: 1,
            bytes: Some(3),
        },
    );
    jobs.progress(id, file("a", Some(3)));
    jobs.progress(id, TransferEvent::Bytes(3));
    assert_eq!(jobs.finish_step(id, Ok(())), Finished::Next);
    let job = jobs.running().unwrap();
    assert_eq!(
        (job.total, job.file.clone(), job.step_files, job.step_sent),
        (None, None, 0, 0)
    );
}

#[test]
fn fraction_counts_finished_steps_and_the_running_steps_bytes() {
    let mut jobs = Jobs::default();
    let id = jobs.push("Two".into(), steps(&["a", "b"])).unwrap();
    assert_eq!(jobs.running().unwrap().fraction(), 0.0);
    jobs.progress(
        id,
        TransferEvent::Total {
            files: 1,
            bytes: Some(100),
        },
    );
    jobs.progress(id, file("a", Some(100)));
    jobs.progress(id, TransferEvent::Bytes(50));
    assert_eq!(jobs.running().unwrap().fraction(), 0.25);
    jobs.finish_step(id, Ok(()));
    assert_eq!(jobs.running().unwrap().fraction(), 0.5);
}

#[test]
fn fraction_falls_back_to_files_when_the_size_is_unknown() {
    let mut jobs = Jobs::default();
    let id = jobs.push("One".into(), steps(&["docs"])).unwrap();
    jobs.progress(
        id,
        TransferEvent::Total {
            files: 4,
            bytes: None,
        },
    );
    jobs.progress(id, file("docs/1", None));
    // The file in progress isn't counted as done yet.
    assert_eq!(jobs.running().unwrap().fraction(), 0.0);
    jobs.progress(id, file("docs/2", None));
    jobs.progress(id, file("docs/3", None));
    assert_eq!(jobs.running().unwrap().fraction(), 0.5);
}

#[test]
fn fraction_never_passes_the_running_steps_share() {
    let mut jobs = Jobs::default();
    let id = jobs.push("One".into(), steps(&["a"])).unwrap();
    jobs.progress(
        id,
        TransferEvent::Total {
            files: 1,
            bytes: Some(10),
        },
    );
    // A file that grew while being sent reports more than the total.
    jobs.progress(id, TransferEvent::Bytes(25));
    assert_eq!(jobs.running().unwrap().fraction(), 1.0);
}

#[test]
fn fraction_with_an_empty_total_counts_only_finished_steps() {
    let mut jobs = Jobs::default();
    let id = jobs.push("Two".into(), steps(&["a", "b"])).unwrap();
    jobs.progress(
        id,
        TransferEvent::Total {
            files: 0,
            bytes: Some(0),
        },
    );
    assert_eq!(jobs.running().unwrap().fraction(), 0.0);
}
