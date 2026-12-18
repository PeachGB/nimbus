use super::*;
use std::path::Path;

fn file(name: &str) -> Entry {
    Entry {
        name: name.to_string(),
        kind: EntryKind::File,
        size: Some(1),
        modified: None,
    }
}

fn folder(name: &str) -> Entry {
    Entry {
        name: name.to_string(),
        kind: EntryKind::Folder,
        size: None,
        modified: None,
    }
}

fn names(browser: &Browser) -> Vec<&str> {
    browser.visible().map(|e| e.name.as_str()).collect()
}

fn at(vault: &str, path: &str) -> Location {
    Location {
        vault: Some(vault.to_string()),
        binding: None,
        path: PathBuf::from(path),
    }
}

#[test]
fn child_of_home_is_a_vault_root_and_child_of_a_folder_is_a_subfolder() {
    assert_eq!(Location::home().child("docs-vault"), at("docs-vault", "/"));
    assert_eq!(at("v", "/").child("a"), at("v", "/a"));
    assert_eq!(at("v", "/a").child("b c"), at("v", "/a/b c"));
}

#[test]
fn crumbs_lead_from_the_vault_list_down_to_here() {
    let crumbs = at("v", "/a/b").crumbs();
    let labels: Vec<&str> = crumbs.iter().map(|(label, _)| label.as_str()).collect();
    assert_eq!(labels, [HOME_LABEL, "v", "a", "b"]);
    let targets: Vec<Location> = crumbs.into_iter().map(|(_, target)| target).collect();
    assert_eq!(
        targets,
        [
            Location::home(),
            at("v", "/"),
            at("v", "/a"),
            at("v", "/a/b")
        ]
    );
}

#[test]
fn crumbs_at_home_and_at_a_vault_root() {
    assert_eq!(
        Location::home().crumbs(),
        [(HOME_LABEL.to_string(), Location::home())]
    );
    let crumbs = at("v", "/").crumbs();
    assert_eq!(crumbs.len(), 2);
    assert_eq!(crumbs[1], ("v".to_string(), at("v", "/")));
}

#[test]
fn crumbs_name_only_the_folders_whatever_the_root_looks_like() {
    // The platform's own root is a backslash on Windows, where it used to become a breadcrumb
    // of its own; `/` is what nimbus-core reports everywhere.
    for root in ["/", std::path::MAIN_SEPARATOR_STR] {
        let location = Location {
            vault: Some("v".to_string()),
            binding: None,
            path: PathBuf::from(root).join("a"),
        };
        let labels: Vec<String> = location.crumbs().into_iter().map(|(l, _)| l).collect();
        assert_eq!(labels, [HOME_LABEL, "v", "a"], "root {root:?}");
    }
}

#[test]
fn title_names_the_vault_and_path() {
    assert_eq!(at("v", "/a").title(), "v:/a");
    assert_eq!(Location::home().title(), HOME_LABEL);
}

#[test]
fn from_object_keeps_a_files_size_but_not_a_folders() {
    let mut meta = nimbus_vault::object::Metadata::new();
    meta.set_size(42);
    let leaf = Object::Leaf {
        name: "a.txt".into(),
        id: "a.txt".into(),
        meta: meta.clone(),
    };
    let branch = Object::Branch {
        name: "docs".into(),
        id: "docs".into(),
        meta,
        children: None,
    };
    let leaf = Entry::from_object(&leaf).unwrap();
    assert_eq!((leaf.kind, leaf.size), (EntryKind::File, Some(42)));
    let branch = Entry::from_object(&branch).unwrap();
    assert_eq!((branch.kind, branch.size), (EntryKind::Folder, None));
    assert!(Entry::from_object(&Object::root()).is_none());
}

#[test]
fn sort_puts_folders_first_then_names_ignoring_case() {
    let mut entries = vec![
        file("b.txt"),
        folder("zeta"),
        file("A.txt"),
        folder("Alpha"),
    ];
    sort_entries(&mut entries);
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["Alpha", "zeta", "A.txt", "b.txt"]);
}

#[test]
fn show_keeps_the_selection_of_entries_still_there_in_the_same_place() {
    let mut browser = Browser::default();
    let here = at("v", "/");
    browser.show(here.clone(), Ok(vec![file("a"), file("b")]));
    browser.select_only("a".into());
    browser.show(here.clone(), Ok(vec![file("a"), file("c")]));
    assert!(browser.is_selected("a"));
    browser.select_only("c".into());
    browser.show(here, Ok(vec![file("a")]));
    assert!(
        browser.selection.is_empty(),
        "c is gone, so it can't stay selected"
    );
}

#[test]
fn same_place_ignores_the_captured_binding_and_show_keeps_selection() {
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::vault_session(dir.path(), &["v"]);
    let binding = session.app().bind("v").unwrap();
    let bound = at("v", "/").with_binding(binding);
    let unbound = at("v", "/");
    assert!(bound.same_place(&unbound));
    assert!(!bound.same_place(&at("v", "/x")));
    assert!(!bound.same_place(&at("w", "/")));
    assert!(!Location::home().same_place(&bound));

    let mut browser = Browser::default();
    browser.show(unbound, Ok(vec![file("a")]));
    browser.select_only("a".into());
    browser.show(bound, Ok(vec![file("a")]));
    assert!(
        browser.is_selected("a"),
        "the same place keeps selection when only its binding changes"
    );
}

#[tokio::test]
async fn show_clears_the_selection_when_both_locations_are_bound_to_different_registrations() {
    let dir = tempfile::tempdir().unwrap();
    let session = crate::support::vault_session(dir.path(), &["v"]);
    let old_binding = session.app().bind("v").unwrap();
    let mut browser = Browser::default();
    browser.show(at("v", "/").with_binding(old_binding), Ok(vec![file("a")]));
    browser.select_only("a".into());

    let same = at("v", "/").with_binding(session.app().bind("v").unwrap());
    browser.show(same, Ok(vec![file("a")]));
    assert!(
        browser.is_selected("a"),
        "the same registration keeps the selection"
    );

    let replacement_root = dir.path().join("v-replacement");
    crate::support::reload_vault_config(&dir.path().join("v.toml"), "v", &replacement_root);
    let change = session.clone().add_vault(dir.path().join("v.toml")).await;
    assert_eq!(change.replaced.as_deref(), Some("v"));
    let new_binding = session.app().bind("v").unwrap();
    browser.show(at("v", "/").with_binding(new_binding), Ok(vec![file("a")]));
    assert!(
        browser.selection.is_empty() && browser.anchor.is_none(),
        "a selection by name must not carry over to a replacement vault"
    );
}

#[test]
fn show_clears_the_selection_when_the_location_changes() {
    let mut browser = Browser::default();
    browser.show(at("v", "/"), Ok(vec![file("a")]));
    browser.select_only("a".into());
    browser.show(at("v", "/x"), Ok(vec![file("a")]));
    assert!(browser.selection.is_empty());
}

#[test]
fn a_failed_listing_replaces_the_entries_with_the_failure() {
    let mut browser = Browser::default();
    browser.show(at("v", "/"), Ok(vec![file("a")]));
    let failure = Failure {
        summary: "nope".into(),
        detail: None,
        stale: false,
    };
    browser.show(at("v", "/"), Err(failure.clone()));
    assert!(browser.entries.is_empty());
    assert_eq!(browser.listing_error, Some(failure));
    browser.show(at("v", "/"), Ok(vec![file("a")]));
    assert_eq!(browser.listing_error, None);
}

#[test]
fn hidden_entries_are_listed_only_when_asked_and_never_stay_selected() {
    let mut browser = Browser::default();
    browser.show(at("v", "/"), Ok(vec![file(".secret"), file("plain")]));
    assert_eq!(names(&browser), ["plain"]);
    browser.set_show_hidden(true);
    assert_eq!(names(&browser), [".secret", "plain"]);
    browser.select_only(".secret".into());
    browser.set_show_hidden(false);
    assert!(browser.selection.is_empty());
    assert_eq!(browser.location.path, Path::new("/"));
}
