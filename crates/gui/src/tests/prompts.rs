use super::*;
use crate::browser::Location;
use crate::session::ProgressBatch;
use crate::support::{replace_vault, vault_session};
use crate::transfer::Step;
use futures::channel::mpsc;

#[tokio::test]
async fn an_unbound_new_folder_prompt_is_refused_after_the_vault_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let session = vault_session(dir.path(), &["A"]);
    // A restored tab whose listing failed keeps its vault location unbound.
    let op = Op::NewFolder {
        dest: Location::vault_root("A"),
    };
    let replacement = replace_vault(&session, dir.path(), "A").await;

    let failure = checked_op(op).unwrap_err();
    assert_eq!(failure.summary, "Open the folder again first.");
    assert!(!failure.stale, "{failure:?}");
    assert!(
        std::fs::read_dir(&replacement).unwrap().next().is_none(),
        "the replacement vault must be untouched"
    );
    assert!(
        std::fs::read_dir(dir.path().join("A"))
            .unwrap()
            .next()
            .is_none(),
        "the original vault must be untouched"
    );
}

#[tokio::test]
async fn a_bound_new_folder_prompt_still_creates_the_folder() {
    let dir = tempfile::tempdir().unwrap();
    let session = vault_session(dir.path(), &["A"]);
    let location = session
        .clone()
        .goto(Location::vault_root("A"))
        .await
        .snapshot
        .location;
    let op = checked_op(Op::NewFolder { dest: location }).unwrap();
    let step = Step {
        op,
        name: "fresh".into(),
        force: false,
    };
    let (sender, _receiver) = mpsc::unbounded();
    session
        .clone()
        .run(step, ProgressBatch::new(sender))
        .await
        .unwrap();
    assert!(dir.path().join("A/fresh").is_dir());
}
