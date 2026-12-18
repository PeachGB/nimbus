use super::*;

#[test]
fn core_warning_markers_become_levels() {
    assert_eq!(
        parse_core_warning("WARNING: key file is world-readable"),
        (Level::Warning, "key file is world-readable".to_string())
    );
    assert_eq!(
        parse_core_warning("NOTE: vault 'v' was registered as a"),
        (Level::Info, "vault 'v' was registered as a".to_string())
    );
    assert_eq!(
        parse_core_warning("something unmarked"),
        (Level::Warning, "something unmarked".to_string())
    );
}

#[test]
fn a_failure_keeps_the_whole_error_chain_as_its_detail() {
    let error = anyhow::anyhow!("root cause").context("outer");
    let failure = Failure::new("Couldn't do it.", &error);
    assert_eq!(failure.summary, "Couldn't do it.");
    assert_eq!(failure.detail.as_deref(), Some("outer: root cause"));
}

#[tokio::test]
async fn a_stale_vault_name_with_an_apostrophe_is_shown_whole() {
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::vault_session(dir.path(), &["O'Brien"]);
    let binding = session.app().bind("O'Brien").unwrap();
    crate::support::replace_vault(&session, dir.path(), "O'Brien").await;
    let error = session
        .app()
        .list_at(&binding, std::path::Path::new("/"))
        .await
        .unwrap_err();
    let failure = Failure::stale("This folder couldn't be loaded", &error);
    assert!(failure.stale);
    assert_eq!(
        failure.summary,
        "This folder couldn't be loaded: “O'Brien” was removed or replaced."
    );
}
