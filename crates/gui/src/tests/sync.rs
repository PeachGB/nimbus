use super::*;
use crate::browser::Location;
use crate::panels::Model;
use crate::session::Session;
use crate::support::report as snapshot;
use nimbus_vault::vault::{SyncConflict, SyncReport};

fn report(conflicts: Vec<(&str, &str, bool)>) -> SyncReport {
    SyncReport {
        copied: vec![],
        unchanged: 0,
        conflicts: conflicts
            .into_iter()
            .map(|(id, reason, can_force)| SyncConflict {
                id: id.into(),
                reason: reason.to_string(),
                can_force,
            })
            .collect(),
    }
}

#[test]
fn peer_vaults_drop_the_local_working_vault_case_insensitively() {
    let vaults = vec![
        "LOCAL".to_string(),
        "local".to_string(),
        "Backup".to_string(),
        "photos".to_string(),
    ];
    assert_eq!(
        peer_vaults(&vaults),
        vec!["Backup".to_string(), "photos".to_string()]
    );
}

#[test]
fn peer_vaults_is_empty_with_only_a_local_vault() {
    assert!(peer_vaults(&["LOCAL".to_string()]).is_empty());
}

#[test]
fn overlapping_starts_keep_a_vault_busy_until_every_call_finishes() {
    let mut state = SyncState::default();
    state.start("Backup");
    state.start("Backup");
    assert!(state.is_busy("Backup"));
    assert_eq!(state.outcome("Backup"), None);

    state.finish("Backup", Direction::Push, report(vec![]));
    assert!(
        state.is_busy("Backup"),
        "the other in-flight call still owns the vault"
    );
    assert!(state.outcome("Backup").is_some());

    state.finish("Backup", Direction::Push, report(vec![]));
    assert!(!state.is_busy("Backup"));
}

#[test]
fn abandon_releases_one_count_without_recording_an_outcome() {
    let mut state = SyncState::default();
    state.start("Backup");
    state.start("Backup");
    state.abandon("Backup");
    assert!(state.is_busy("Backup"));
    assert_eq!(state.outcome("Backup"), None);
    state.abandon("Backup");
    assert!(!state.is_busy("Backup"));
}

#[test]
fn finish_keeps_the_latest_report_and_its_direction() {
    let mut state = SyncState::default();
    state.finish(
        "Backup",
        Direction::Push,
        report(vec![("a.txt", "newer", true)]),
    );
    let outcome = state.outcome("Backup").unwrap();
    assert_eq!(outcome.direction, Direction::Push);
    assert_eq!(outcome.report.conflicts.len(), 1);

    state.finish("Backup", Direction::Pull, report(vec![]));
    let outcome = state.outcome("Backup").unwrap();
    assert_eq!(outcome.direction, Direction::Pull);
    assert!(outcome.report.conflicts.is_empty());
}

#[test]
fn forgetting_a_vault_clears_its_outcome_and_busy_count() {
    let mut state = SyncState::default();
    state.start("Backup");
    state.start("Backup");
    state.finish("Backup", Direction::Push, report(vec![]));
    state.forget("Backup");
    assert!(!state.is_busy("Backup"));
    assert_eq!(state.outcome("Backup"), None);
}

#[test]
fn forgetting_a_vault_through_the_model_clears_its_sync_outcome() {
    let mut model = Model::new(
        Session::new(Default::default()),
        snapshot(Location::home(), vec![]),
    );
    model.sync.finish("Backup", Direction::Push, report(vec![]));
    assert!(model.sync.outcome("Backup").is_some());
    model.forget_vault_items("Backup");
    assert!(model.sync.outcome("Backup").is_none());
}

#[test]
fn an_outcome_with_forceable_conflicts_is_distinct_from_one_without() {
    let mut state = SyncState::default();
    state.finish(
        "Backup",
        Direction::Push,
        report(vec![("a.txt", "newer at the destination", true)]),
    );
    assert!(
        state
            .outcome("Backup")
            .unwrap()
            .report
            .has_forceable_conflicts()
    );
    state.finish(
        "Backup",
        Direction::Push,
        report(vec![("a.txt", "is a folder on the other side", false)]),
    );
    assert!(
        !state
            .outcome("Backup")
            .unwrap()
            .report
            .has_forceable_conflicts()
    );
}

#[test]
fn direction_names_the_destination_side_for_messages() {
    assert_eq!(Direction::Push.verb(), "push");
    assert_eq!(Direction::Pull.verb(), "pull");
    assert_eq!(Direction::Push.destination("Backup"), "the vault “Backup”");
    assert_eq!(
        Direction::Pull.destination("Backup"),
        "the local working vault “LOCAL”"
    );
}

#[test]
fn two_vaults_sync_independently() {
    let mut state = SyncState::default();
    state.start("Backup");
    state.start("photos");
    assert!(state.is_busy("Backup") && state.is_busy("photos"));
    state.finish("Backup", Direction::Push, report(vec![]));
    assert!(!state.is_busy("Backup") && state.is_busy("photos"));
}
