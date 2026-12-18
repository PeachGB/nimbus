use super::*;
use crate::browser::EntryKind;

fn at(vault: &str, path: &str) -> Location {
    Location {
        vault: Some(vault.to_string()),
        binding: None,
        path: PathBuf::from(path),
    }
}

fn item(vault: &str, path: &str, kind: EntryKind) -> Item {
    let path = PathBuf::from(path);
    Item {
        vault: vault.to_string(),
        binding: None,
        name: path.file_name().unwrap().to_string_lossy().into_owned(),
        path,
        kind,
    }
}

fn file(vault: &str, path: &str) -> Source {
    Source::Vault(item(vault, path, EntryKind::File))
}

fn folder(vault: &str, path: &str) -> Source {
    Source::Vault(item(vault, path, EntryKind::Folder))
}

fn local(path: &str, is_folder: bool) -> Source {
    Source::Local {
        path: PathBuf::from(path),
        is_folder,
    }
}

fn existing_file(name: &str) -> Existing {
    Existing {
        name: name.to_string(),
        is_folder: false,
    }
}

fn existing_folder(name: &str) -> Existing {
    Existing {
        name: name.to_string(),
        is_folder: true,
    }
}

/// The names and force flags of finished steps.
fn placed(next: Next) -> Vec<(String, bool)> {
    match next {
        Next::Done(steps) => steps.into_iter().map(|s| (s.name, s.force)).collect(),
        Next::Ask(conflict) => panic!("expected the plan to finish, it asked about {conflict:?}"),
    }
}

fn ask(name: &str, can_replace: bool) -> Next {
    Next::Ask(Conflict {
        name: name.to_string(),
        can_replace,
    })
}

fn taken(names: &[&'static str]) -> Vec<&'static str> {
    names.to_vec()
}

// --- no clash ---

#[test]
fn a_free_name_is_placed_without_force_and_in_order() {
    let mut plan = Plan::new(
        Kind::Copy,
        vec![file("v", "/a/x.txt"), file("v", "/a/y.txt")],
        Dest::Vault(at("v", "/b")),
        vec![existing_file("other.txt")],
    );
    assert_eq!(
        placed(plan.advance()),
        [("x.txt".to_string(), false), ("y.txt".to_string(), false)]
    );
}

#[test]
fn each_source_and_destination_pair_becomes_the_right_op() {
    let dest = at("w", "/in");
    let cases = [
        (
            Kind::Upload,
            local("/home/u/a.txt", false),
            Dest::Vault(dest.clone()),
            Op::Upload {
                local: PathBuf::from("/home/u/a.txt"),
                dest: dest.clone(),
            },
        ),
        (
            Kind::Download,
            file("v", "/a.txt"),
            Dest::Local(PathBuf::from("/home/u/Downloads")),
            Op::Download {
                item: item("v", "/a.txt", EntryKind::File),
                dest: PathBuf::from("/home/u/Downloads"),
            },
        ),
        (
            Kind::Copy,
            file("v", "/a.txt"),
            Dest::Vault(dest.clone()),
            Op::Copy {
                item: item("v", "/a.txt", EntryKind::File),
                dest: dest.clone(),
            },
        ),
        (
            Kind::Move,
            file("v", "/a.txt"),
            Dest::Vault(dest.clone()),
            Op::Move {
                item: item("v", "/a.txt", EntryKind::File),
                dest: dest.clone(),
            },
        ),
    ];
    for (kind, source, to, op) in cases {
        let mut plan = Plan::new(kind, vec![source], to, Vec::new());
        assert_eq!(
            plan.advance(),
            Next::Done(vec![Step {
                op,
                name: "a.txt".to_string(),
                force: false,
            }]),
            "{kind:?}"
        );
    }
}

#[test]
fn a_download_keeps_its_local_destination() {
    let mut plan = Plan::new(
        Kind::Download,
        vec![folder("v", "/photos")],
        Dest::Local(PathBuf::from("/media/usb")),
        Vec::new(),
    );
    let Next::Done(steps) = plan.advance() else {
        panic!("a download into an empty folder shouldn't ask");
    };
    assert!(matches!(
        &steps[0].op,
        Op::Download { dest, .. } if dest == &PathBuf::from("/media/usb")
    ));
}

#[test]
fn a_local_source_into_a_local_folder_is_not_a_step() {
    let mut plan = Plan::new(
        Kind::Copy,
        vec![local("/a.txt", false)],
        Dest::Local(PathBuf::from("/b")),
        Vec::new(),
    );
    assert_eq!(plan.advance(), Next::Done(Vec::new()));
}

// --- clashes ---

#[test]
fn a_file_clashing_with_a_file_asks_and_offers_replace() {
    let mut plan = Plan::new(
        Kind::Upload,
        vec![local("/home/u/notes.txt", false)],
        Dest::Vault(at("v", "/")),
        vec![existing_file("notes.txt")],
    );
    assert_eq!(plan.advance(), ask("notes.txt", true));
}

#[test]
fn a_clash_involving_a_folder_never_offers_replace() {
    for (source, existing) in [
        (local("/home/u/docs", true), existing_folder("docs")),
        (local("/home/u/docs", true), existing_file("docs")),
        (local("/home/u/docs", false), existing_folder("docs")),
    ] {
        let mut plan = Plan::new(
            Kind::Upload,
            vec![source],
            Dest::Vault(at("v", "/")),
            vec![existing],
        );
        assert_eq!(plan.advance(), ask("docs", false));
    }
}

#[test]
fn replace_keeps_the_name_and_forces() {
    let mut plan = Plan::new(
        Kind::Copy,
        vec![file("v", "/a/notes.txt")],
        Dest::Vault(at("v", "/b")),
        vec![existing_file("notes.txt")],
    );
    assert_eq!(plan.advance(), ask("notes.txt", true));
    plan.resolve(Resolution::Replace, false);
    assert_eq!(placed(plan.advance()), [("notes.txt".to_string(), true)]);
}

#[test]
fn keep_both_numbers_the_new_one_and_numbers_accumulate_within_a_plan() {
    let mut plan = Plan::new(
        Kind::Upload,
        vec![
            local("/one/notes.txt", false),
            local("/two/notes.txt", false),
        ],
        Dest::Vault(at("v", "/")),
        vec![existing_file("notes.txt")],
    );
    assert_eq!(plan.advance(), ask("notes.txt", true));
    plan.resolve(Resolution::KeepBoth, false);
    assert_eq!(plan.advance(), ask("notes.txt", true));
    plan.resolve(Resolution::KeepBoth, false);
    assert_eq!(
        placed(plan.advance()),
        [
            ("notes (2).txt".to_string(), false),
            ("notes (3).txt".to_string(), false)
        ]
    );
}

#[test]
fn skip_leaves_the_item_out() {
    let mut plan = Plan::new(
        Kind::Copy,
        vec![file("v", "/a/x.txt"), file("v", "/a/y.txt")],
        Dest::Vault(at("v", "/b")),
        vec![existing_file("x.txt")],
    );
    assert_eq!(plan.advance(), ask("x.txt", true));
    plan.resolve(Resolution::Skip, false);
    assert_eq!(placed(plan.advance()), [("y.txt".to_string(), false)]);
}

#[test]
fn an_answer_for_all_settles_the_later_clashes() {
    let mut plan = Plan::new(
        Kind::Copy,
        vec![
            file("v", "/a/x.txt"),
            file("v", "/a/y.txt"),
            file("v", "/a/z.txt"),
        ],
        Dest::Vault(at("v", "/b")),
        vec![existing_file("x.txt"), existing_file("y.txt")],
    );
    assert_eq!(plan.advance(), ask("x.txt", true));
    plan.resolve(Resolution::Skip, true);
    assert_eq!(placed(plan.advance()), [("z.txt".to_string(), false)]);
}

#[test]
fn replace_for_all_still_asks_about_a_folder() {
    let mut plan = Plan::new(
        Kind::Copy,
        vec![
            file("v", "/a/x.txt"),
            folder("v", "/a/docs"),
            file("v", "/a/y.txt"),
        ],
        Dest::Vault(at("v", "/b")),
        vec![
            existing_file("x.txt"),
            existing_folder("docs"),
            existing_file("y.txt"),
        ],
    );
    assert_eq!(plan.advance(), ask("x.txt", true));
    plan.resolve(Resolution::Replace, true);
    assert_eq!(plan.advance(), ask("docs", false));
    plan.resolve(Resolution::KeepBoth, false);
    assert_eq!(
        placed(plan.advance()),
        [
            ("x.txt".to_string(), true),
            ("docs (2)".to_string(), false),
            ("y.txt".to_string(), true)
        ]
    );
}

#[test]
fn keeping_both_never_asks() {
    let mut plan = Plan::new(
        Kind::Upload,
        vec![local("/tmp/edit/report.odt", false)],
        Dest::Vault(at("v", "/docs")),
        vec![existing_file("report.odt"), existing_file("report (2).odt")],
    )
    .keeping_both();
    assert_eq!(
        placed(plan.advance()),
        [("report (3).odt".to_string(), false)]
    );
}

// --- the item's own folder, and into itself ---

#[test]
fn copying_into_its_own_folder_keeps_both_without_asking() {
    let mut plan = Plan::new(
        Kind::Copy,
        vec![file("v", "/a/notes.txt"), folder("v", "/a/docs")],
        Dest::Vault(at("v", "/a")),
        vec![existing_file("notes.txt"), existing_folder("docs")],
    );
    assert_eq!(
        placed(plan.advance()),
        [
            ("notes (2).txt".to_string(), false),
            ("docs (2)".to_string(), false)
        ]
    );
}

#[test]
fn moving_into_its_own_folder_does_nothing() {
    let mut plan = Plan::new(
        Kind::Move,
        vec![file("v", "/a/notes.txt")],
        Dest::Vault(at("v", "/a")),
        vec![existing_file("notes.txt")],
    );
    assert_eq!(plan.advance(), Next::Done(Vec::new()));
    assert!(plan.refused.is_empty());
}

#[test]
fn the_same_folder_in_another_vault_is_not_its_own_folder() {
    let mut plan = Plan::new(
        Kind::Move,
        vec![file("v", "/a/notes.txt")],
        Dest::Vault(at("w", "/a")),
        vec![existing_file("notes.txt")],
    );
    assert_eq!(plan.advance(), ask("notes.txt", true));
}

#[test]
fn a_folder_into_itself_or_its_own_subfolder_is_refused() {
    for kind in [Kind::Move, Kind::Copy] {
        for dest in ["/docs", "/docs/sub", "/docs/sub/deeper"] {
            let mut plan = Plan::new(
                kind,
                vec![folder("v", "/docs"), file("v", "/x.txt")],
                Dest::Vault(at("v", dest)),
                Vec::new(),
            );
            assert_eq!(
                placed(plan.advance()),
                [("x.txt".to_string(), false)],
                "{kind:?} into {dest}"
            );
            assert_eq!(plan.refused, ["“docs” can't go inside itself."]);
        }
    }
}

#[test]
fn a_sibling_sharing_a_prefix_is_not_inside() {
    let mut plan = Plan::new(
        Kind::Move,
        vec![folder("v", "/docs")],
        Dest::Vault(at("v", "/docs2")),
        Vec::new(),
    );
    assert_eq!(placed(plan.advance()), [("docs".to_string(), false)]);
    assert!(plan.refused.is_empty());
}

// --- titles and descriptions ---

#[test]
fn the_title_names_the_kind_and_count() {
    let plan = |kind| Plan::new(kind, Vec::new(), Dest::Vault(at("v", "/")), Vec::new());
    assert_eq!(plan(Kind::Upload).title(1), "Uploading 1 item");
    assert_eq!(plan(Kind::Download).title(3), "Downloading 3 items");
    assert_eq!(plan(Kind::Copy).title(2), "Copying 2 items");
    assert_eq!(plan(Kind::Move).title(0), "Moving 0 items");
}

#[test]
fn describe_says_what_each_step_does() {
    let notes = item("v", "/a/notes.txt", EntryKind::File);
    let step = |op, name: &str| Step {
        op,
        name: name.to_string(),
        force: false,
    };
    let dest = at("v", "/b");
    let cases = [
        (
            step(
                Op::Upload {
                    local: PathBuf::from("/x/a.txt"),
                    dest: dest.clone(),
                },
                "a (2).txt",
            ),
            "Uploading “a (2).txt”",
        ),
        (
            step(
                Op::Download {
                    item: notes.clone(),
                    dest: PathBuf::from("/tmp"),
                },
                "notes.txt",
            ),
            "Downloading “notes.txt”",
        ),
        (
            step(
                Op::Copy {
                    item: notes.clone(),
                    dest: dest.clone(),
                },
                "notes (2).txt",
            ),
            "Copying “notes.txt”",
        ),
        (
            step(
                Op::Move {
                    item: notes.clone(),
                    dest: dest.clone(),
                },
                "notes.txt",
            ),
            "Moving “notes.txt”",
        ),
        (
            step(
                Op::Delete {
                    item: notes.clone(),
                },
                "notes.txt",
            ),
            "Deleting “notes.txt”",
        ),
        (
            step(
                Op::Rename {
                    item: notes.clone(),
                },
                "todo.txt",
            ),
            "Renaming “notes.txt” to “todo.txt”",
        ),
        (
            step(Op::NewFolder { dest }, "Reports"),
            "Creating the folder “Reports”",
        ),
    ];
    for (step, expected) in cases {
        assert_eq!(step.describe(), expected);
    }
}

#[test]
fn a_local_sources_name_is_its_last_component() {
    assert_eq!(local("/home/u/a b.txt", false).name(), "a b.txt");
    assert_eq!(file("v", "/x/y.txt").name(), "y.txt");
}

// --- unique_name ---

#[test]
fn unique_name_numbers_before_the_extension() {
    assert_eq!(
        unique_name("notes.txt", &taken(&["notes.txt"]), false),
        "notes (2).txt"
    );
    assert_eq!(
        unique_name("notes.txt", &taken(&["notes.txt", "notes (2).txt"]), false),
        "notes (3).txt"
    );
}

#[test]
fn unique_name_uses_the_last_dot_only() {
    assert_eq!(
        unique_name("archive.tar.gz", &taken(&["archive.tar.gz"]), false),
        "archive.tar (2).gz"
    );
}

#[test]
fn unique_name_keeps_a_leading_dot_and_extensionless_names_whole() {
    assert_eq!(
        unique_name(".bashrc", &taken(&[".bashrc"]), false),
        ".bashrc (2)"
    );
    assert_eq!(
        unique_name("Makefile", &taken(&["Makefile"]), false),
        "Makefile (2)"
    );
    assert_eq!(
        unique_name("docs", &taken(&["docs", "docs (2)"]), false),
        "docs (3)"
    );
}

#[test]
fn unique_name_starts_at_two_even_when_the_name_itself_is_free() {
    assert_eq!(unique_name("new.txt", &taken(&[]), false), "new (2).txt");
}

#[test]
fn an_item_placed_by_the_same_batch_is_never_offered_for_replacing() {
    // Two files called notes.txt from different folders, into a folder without one.
    let sources = vec![
        Source::Local {
            path: PathBuf::from("/one/notes.txt"),
            is_folder: false,
        },
        Source::Local {
            path: PathBuf::from("/two/notes.txt"),
            is_folder: false,
        },
    ];
    let mut plan = Plan::new(
        Kind::Upload,
        sources,
        Dest::Vault(Location::vault_root("v")),
        Vec::new(),
    );
    assert_eq!(
        plan.advance(),
        Next::Ask(Conflict {
            name: "notes.txt".into(),
            can_replace: false
        })
    );
}

// --- names differing only in case ---

#[test]
fn where_case_is_folded_a_name_differing_only_in_case_clashes() {
    let mut plan = Plan::new(
        Kind::Upload,
        vec![local("/home/u/Notes.txt", false)],
        Dest::Vault(at("v", "/docs")),
        vec![existing_file("notes.txt")],
    );
    plan.fold_case = true;
    assert_eq!(
        plan.advance(),
        Next::Ask(Conflict {
            name: "Notes.txt".into(),
            can_replace: true
        })
    );
    // Keep both skips numbers taken in any case too.
    plan.taken.push(Taken {
        existing: existing_file("notes (2).txt"),
        by_plan: false,
    });
    plan.resolve(Resolution::KeepBoth, false);
    assert_eq!(
        placed(plan.advance()),
        [("Notes (3).txt".to_string(), false)]
    );
}

#[test]
fn where_case_is_folded_two_sources_differing_only_in_case_clash_with_each_other() {
    let mut plan = Plan::new(
        Kind::Upload,
        vec![
            local("/home/u/a/README", false),
            local("/home/u/b/readme", false),
        ],
        Dest::Vault(at("v", "/docs")),
        Vec::new(),
    );
    plan.fold_case = true;
    assert_eq!(
        plan.advance(),
        Next::Ask(Conflict {
            name: "readme".into(),
            can_replace: false
        }),
        "never offered for replacing what the batch just placed"
    );
}

#[test]
fn where_case_tells_names_apart_they_dont_clash() {
    let mut plan = Plan::new(
        Kind::Upload,
        vec![local("/home/u/Notes.txt", false)],
        Dest::Vault(at("v", "/docs")),
        vec![existing_file("notes.txt")],
    );
    plan.fold_case = false;
    assert_eq!(placed(plan.advance()), [("Notes.txt".to_string(), false)]);
}

#[test]
fn case_is_folded_on_macos_and_windows_only() {
    assert_eq!(
        FOLD_CASE,
        cfg!(any(target_os = "macos", target_os = "windows"))
    );
    assert!(same_name("Ärger.TXT", "ärger.txt", true));
    assert!(!same_name("Ärger.TXT", "ärger.txt", false));
    assert_eq!(
        unique_name("a.txt", &taken(&["A (2).TXT"]), true),
        "a (3).txt"
    );
}

#[test]
fn replacing_an_existing_file_reserves_its_name_for_the_first_source_in_the_batch() {
    let mut plan = Plan::new(
        Kind::Copy,
        vec![file("v", "/a/notes.txt"), file("v", "/c/notes.txt")],
        Dest::Vault(at("v", "/b")),
        vec![existing_file("notes.txt")],
    );
    assert_eq!(plan.advance(), ask("notes.txt", true));
    plan.resolve(Resolution::Replace, true);
    assert_eq!(plan.advance(), ask("notes.txt", false));
    plan.resolve(Resolution::KeepBoth, false);
    assert_eq!(
        placed(plan.advance()),
        [("notes.txt".into(), true), ("notes (2).txt".into(), false)]
    );
}
