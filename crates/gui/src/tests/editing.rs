use super::*;
use crate::browser::EntryKind;
use crate::notice::Failure;
use nimbus_vault::object::{Metadata, ObjectId};

fn leaf(name: &str, size: u64) -> Object {
    let mut meta = Metadata::new();
    meta.set_size(size);
    Object::Leaf {
        name: name.to_string(),
        id: ObjectId::from(name),
        meta,
    }
}

fn seen(len: u64, hash: u64) -> Seen {
    Seen {
        modified: None,
        len,
        hash,
    }
}

fn opened(editing: &mut Editing, name: &str) -> u64 {
    let id = editing.next_id();
    editing.add(OpenedFile {
        id,
        item: Item {
            vault: "v".to_string(),
            binding: None,
            path: PathBuf::from("/").join(name),
            name: name.to_string(),
            kind: EntryKind::File,
        },
        baseline: leaf(name, 1),
        path: PathBuf::from("/tmp/nimbus-gui-test").join(name),
        seen: seen(1, 1),
    });
    id
}

fn ids(files: &[OpenedFile]) -> Vec<u64> {
    files.iter().map(|f| f.id).collect()
}

#[test]
fn ids_are_unique_and_nothing_is_open_at_first() {
    let mut editing = Editing::default();
    assert!(editing.is_empty());
    let a = editing.next_id();
    let b = editing.next_id();
    assert_ne!(a, b);
}

#[test]
fn reopening_the_same_copy_replaces_the_old_entry() {
    let mut editing = Editing::default();
    let first = opened(&mut editing, "a.txt");
    let second = opened(&mut editing, "a.txt");
    assert!(editing.get(first).is_none());
    assert!(editing.get(second).is_some());
    assert_eq!(ids(&editing.start_checks()), [second]);
}

#[test]
fn a_file_is_not_checked_again_while_its_check_is_in_flight() {
    let mut editing = Editing::default();
    let a = opened(&mut editing, "a.txt");
    let b = opened(&mut editing, "b.txt");
    assert_eq!(ids(&editing.start_checks()), [a, b]);
    assert!(editing.start_checks().is_empty());

    editing.apply(a, &Check::Unchanged);
    assert_eq!(ids(&editing.start_checks()), [a]);
}

#[test]
fn touched_and_failed_move_seen_on_but_keep_the_baseline() {
    let mut editing = Editing::default();
    let a = opened(&mut editing, "a.txt");
    editing.start_checks();
    editing.apply(a, &Check::Touched { seen: seen(2, 2) });
    assert_eq!(editing.get(a).unwrap().seen, seen(2, 2));

    editing.start_checks();
    editing.apply(
        a,
        &Check::Failed {
            failure: Failure {
                summary: "couldn't save".into(),
                detail: None,
                stale: false,
            },
            seen: seen(3, 3),
        },
    );
    let file = editing.get(a).unwrap();
    assert_eq!(file.seen, seen(3, 3));
    assert_eq!(file.baseline.get_meta().unwrap().size, Some(1));
    // A failure is not paused: its seen state advances above, so it is checked again on a
    // later poll and only retries after the copy changes again.
    assert_eq!(ids(&editing.start_checks()), [a]);
}

#[test]
fn saved_moves_both_the_baseline_and_seen_on() {
    let mut editing = Editing::default();
    let a = opened(&mut editing, "a.txt");
    editing.start_checks();
    editing.apply(
        a,
        &Check::Saved {
            baseline: leaf("a.txt", 42),
            seen: seen(42, 9),
        },
    );
    let file = editing.get(a).unwrap();
    assert_eq!(file.seen, seen(42, 9));
    assert_eq!(file.baseline.get_meta().unwrap().size, Some(42));
}

#[test]
fn a_clash_pauses_the_file_until_resumed() {
    let mut editing = Editing::default();
    let a = opened(&mut editing, "a.txt");
    let b = opened(&mut editing, "b.txt");
    editing.start_checks();
    editing.apply(a, &Check::ChangedMeanwhile { seen: seen(5, 5) });
    editing.apply(b, &Check::Unchanged);
    assert_eq!(editing.get(a).unwrap().seen, seen(5, 5));
    assert_eq!(ids(&editing.start_checks()), [b]);

    editing.apply(b, &Check::Unchanged);
    editing.resume(a, Some(leaf("a.txt", 7)));
    assert_eq!(ids(&editing.start_checks()), [a, b]);
    assert_eq!(
        editing.get(a).unwrap().baseline.get_meta().unwrap().size,
        Some(7)
    );
}

#[test]
fn resuming_without_a_baseline_keeps_the_old_one() {
    let mut editing = Editing::default();
    let a = opened(&mut editing, "a.txt");
    editing.start_checks();
    editing.apply(a, &Check::ChangedMeanwhile { seen: seen(5, 5) });
    editing.resume(a, None);
    assert_eq!(
        editing.get(a).unwrap().baseline.get_meta().unwrap().size,
        Some(1)
    );
    assert_eq!(ids(&editing.start_checks()), [a]);
}

#[test]
fn forget_stops_watching_and_returns_the_file() {
    let mut editing = Editing::default();
    let a = opened(&mut editing, "a.txt");
    editing.start_checks();
    editing.apply(a, &Check::ChangedMeanwhile { seen: seen(5, 5) });

    let forgotten = editing.forget(a).unwrap();
    assert_eq!(forgotten.item.name, "a.txt");
    assert!(editing.is_empty());
    assert!(editing.start_checks().is_empty());
    assert!(editing.forget(a).is_none());
}

#[test]
fn a_check_coming_back_for_a_forgotten_file_is_ignored() {
    let mut editing = Editing::default();
    let a = opened(&mut editing, "a.txt");
    editing.start_checks();
    editing.forget(a);
    editing.apply(a, &Check::ChangedMeanwhile { seen: seen(5, 5) });
    assert!(editing.get(a).is_none());
    assert!(editing.is_empty());
}

fn failed() -> Check {
    Check::Failed {
        failure: Failure {
            summary: "no".into(),
            detail: None,
            stale: false,
        },
        seen: seen(2, 2),
    }
}

fn names(kept: &[Kept]) -> Vec<&str> {
    kept.iter().map(|k| k.name.as_str()).collect()
}

#[test]
fn only_edits_that_arent_in_the_vault_are_left_behind() {
    let mut editing = Editing::default();
    let clean = opened(&mut editing, "clean.txt");
    let failing = opened(&mut editing, "failing.txt");
    let clashed = opened(&mut editing, "clashed.txt");
    let out = opened(&mut editing, "out.txt");
    let _ = editing.start_checks();
    editing.apply(clean, &Check::Unchanged);
    editing.apply(failing, &failed());
    editing.apply(clashed, &Check::ChangedMeanwhile { seen: seen(2, 2) });
    // `out`'s check never came back.
    assert_eq!(
        names(&editing.left_behind()),
        ["failing.txt", "clashed.txt", "out.txt"]
    );
    editing.apply(out, &Check::Unchanged);
    assert_eq!(
        names(&editing.left_behind()),
        ["failing.txt", "clashed.txt"]
    );
}

#[test]
fn a_write_that_works_after_a_failure_clears_it() {
    let mut editing = Editing::default();
    let id = opened(&mut editing, "a.txt");
    editing.apply(id, &failed());
    editing.apply(
        id,
        &Check::Saved {
            baseline: leaf("a.txt", 2),
            seen: seen(3, 3),
        },
    );
    assert!(editing.left_behind().is_empty());
}

#[test]
fn a_clash_settled_by_overwriting_clears_it() {
    let mut editing = Editing::default();
    let id = opened(&mut editing, "a.txt");
    editing.apply(id, &Check::ChangedMeanwhile { seen: seen(2, 2) });
    editing.resume(id, Some(leaf("a.txt", 2)));
    assert!(editing.left_behind().is_empty());
}

#[test]
fn a_kept_copy_is_no_longer_watched_but_still_left_behind() {
    let mut editing = Editing::default();
    let id = opened(&mut editing, "a.txt");
    let kept = editing.keep(id).expect("it was open");
    assert_eq!(kept.path, PathBuf::from("/tmp/nimbus-gui-test/a.txt"));
    assert!(editing.is_empty());
    assert_eq!(editing.left_behind(), [kept]);
    assert!(editing.keep(id).is_none(), "only once");
}

#[test]
fn the_upload_of_a_copy_is_tied_to_its_job_until_the_file_is_forgotten() {
    let mut editing = Editing::default();
    let id = opened(&mut editing, "a.txt");
    editing.copying(id, 7);
    assert_eq!(editing.copied_by(7), Some(id));
    assert_eq!(editing.copied_by(8), None);
    editing.forget(id);
    assert_eq!(editing.copied_by(7), None);
}
