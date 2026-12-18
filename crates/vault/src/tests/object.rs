use super::*;

#[test]
fn object_id_from_string_and_str() {
    let a = ObjectId::from(String::from("abc"));
    let b = ObjectId::from("abc");
    assert_eq!(a.as_str(), "abc");
    assert_eq!(b.as_str(), "abc");
    assert_eq!(a.as_ref(), "abc");
    assert_eq!(format!("{a}"), "abc");
    let s: String = a.into();
    assert_eq!(s, "abc");
}

#[test]
fn object_id_default_and_is_root() {
    let default_id = ObjectId::default();
    assert_eq!(default_id.as_str(), crate::ROOT_ID);
    assert!(default_id.is_root());
    assert!(!ObjectId::from("child").is_root());
}

#[test]
fn metadata_builder_sets_fields() {
    let mut meta = Metadata::new();
    meta.set_size(42)
        .set_content_type("text/plain".to_string())
        .add_extra("k".to_string(), "v".to_string());

    assert_eq!(meta.size, Some(42));
    assert_eq!(meta.content_type.as_deref(), Some("text/plain"));
    assert_eq!(meta.extra.get("k").map(String::as_str), Some("v"));
    assert!(meta.modified.is_none());
}

#[test]
fn metadata_default_is_empty() {
    let meta = Metadata::default();
    assert!(meta.size.is_none());
    assert!(meta.content_type.is_none());
    assert!(meta.modified.is_none());
    assert!(meta.extra.is_empty());
}

#[test]
fn root_object_has_slash_id_and_no_children() {
    let root = Object::root();
    assert_eq!(root.get_id().as_str(), crate::ROOT_ID);
    assert_eq!(root.get_name(), crate::ROOT_NAME);
    assert!(root.get_meta().is_none());
}

#[test]
fn leaf_and_branch_accessors() {
    let leaf = Object::leaf("file".to_string(), ObjectId::from("f1"), Metadata::new());
    assert_eq!(leaf.get_id().as_str(), "f1");
    assert_eq!(leaf.get_name(), "file");
    assert!(leaf.get_meta().is_some());

    let branch = Object::branch(
        "dir".to_string(),
        ObjectId::from("d1"),
        Metadata::new(),
        vec![ObjectId::from("f1")],
    );
    assert_eq!(branch.get_id().as_str(), "d1");
    assert_eq!(branch.get_name(), "dir");
    match branch {
        Object::Branch { children, .. } => {
            assert_eq!(children.unwrap().len(), 1);
        }
        _ => panic!("expected branch"),
    }
}

#[test]
fn push_leaf_onto_root_appends_child() {
    let mut root = Object::root();
    root.push(
        ObjectType::Leaf,
        "file".to_string(),
        ObjectId::from("f1"),
        Metadata::new(),
        None,
    )
    .unwrap();

    match &root {
        Object::Root { children, .. } => {
            let children = children.as_ref().unwrap();
            assert_eq!(children.len(), 1);
            assert_eq!(children[0].as_str(), "f1");
        }
        _ => panic!("expected root"),
    }
}

#[test]
fn push_multiple_children_appends_in_order() {
    let mut branch = Object::branch(
        "dir".to_string(),
        ObjectId::from("d1"),
        Metadata::new(),
        vec![],
    );
    branch
        .push(
            ObjectType::Leaf,
            "a".to_string(),
            ObjectId::from("a"),
            Metadata::new(),
            None,
        )
        .unwrap();
    branch
        .push(
            ObjectType::Branch,
            "b".to_string(),
            ObjectId::from("b"),
            Metadata::new(),
            Some(vec![ObjectId::from("nested")]),
        )
        .unwrap();

    match branch {
        Object::Branch { children, .. } => {
            let children = children.unwrap();
            assert_eq!(children.len(), 2);
            assert_eq!(children[0].as_str(), "a");
            assert_eq!(children[1].as_str(), "b");
        }
        _ => panic!("expected branch"),
    }
}

#[test]
fn push_onto_leaf_is_invalid() {
    let mut leaf = Object::leaf("file".to_string(), ObjectId::from("f1"), Metadata::new());
    let result = leaf.push(
        ObjectType::Leaf,
        "child".to_string(),
        ObjectId::from("c1"),
        Metadata::new(),
        None,
    );
    assert!(matches!(result, Err(VaultError::InvalidMethodCall)));
}

#[test]
fn changed_is_false_for_identical_metadata() {
    let a = Object::leaf("file".to_string(), ObjectId::from("f1"), Metadata::new());
    let b = Object::leaf("file".to_string(), ObjectId::from("f1"), Metadata::new());
    assert!(!a.changed(&b));
}

#[test]
fn changed_is_true_for_diverging_metadata() {
    let mut remote_meta = Metadata::new();
    remote_meta.set_size(42);
    let a = Object::leaf("file".to_string(), ObjectId::from("f1"), Metadata::new());
    let b = Object::leaf("file".to_string(), ObjectId::from("f1"), remote_meta);
    assert!(a.changed(&b));
}

#[test]
fn changed_is_false_when_either_side_has_no_metadata() {
    let root = Object::root();
    let leaf = Object::leaf("file".to_string(), ObjectId::from("f1"), Metadata::new());
    assert!(!root.changed(&leaf));
    assert!(!leaf.changed(&root));
}

#[test]
fn pushing_root_object_type_is_invalid() {
    let mut root = Object::root();
    let result = root.push(
        ObjectType::Root,
        "x".to_string(),
        ObjectId::from("x"),
        Metadata::new(),
        None,
    );
    assert!(matches!(result, Err(VaultError::InvalidMethodCall)));
}

#[test]
fn validate_name_accepts_ordinary_names() {
    for name in [
        "notes.txt",
        "a#b",
        "sp ace",
        "50%",
        "ñandú",
        ".hidden",
        "...",
        "a..b",
    ] {
        assert!(validate_name(name).is_ok(), "{name:?} should be accepted");
    }
}

#[test]
fn validate_name_rejects_names_that_are_not_one_path_component() {
    for name in ["", ".", "..", "../x", "a/b", "/etc/passwd", "a\\b", "a\0b"] {
        assert!(
            matches!(validate_name(name), Err(VaultError::InvalidName(_))),
            "{name:?} should be rejected"
        );
    }
}

fn leaf_with(size: u64, modified: Option<i64>) -> Object {
    let mut meta = Metadata::new();
    meta.set_size(size);
    if let Some(secs) = modified {
        meta.set_modified(chrono::DateTime::from_timestamp(secs, 0).unwrap());
    }
    Object::Leaf {
        name: "a".to_string(),
        id: ObjectId::from("a"),
        meta,
    }
}

#[test]
fn compare_knows_which_side_is_newer() {
    assert_eq!(
        leaf_with(1, Some(100)).compare(&leaf_with(1, Some(100))),
        SyncDecision::Same
    );
    assert_eq!(
        leaf_with(1, Some(200)).compare(&leaf_with(9, Some(100))),
        SyncDecision::SourceNewer
    );
    assert_eq!(
        leaf_with(1, Some(100)).compare(&leaf_with(9, Some(200))),
        SyncDecision::DestNewer
    );
    // Not enough information: copy rather than silently skipping (old `changed()` skipped).
    assert_eq!(
        leaf_with(1, None).compare(&leaf_with(2, None)),
        SyncDecision::Unknown
    );
    assert_eq!(
        leaf_with(1, Some(100)).compare(&leaf_with(2, Some(100))),
        SyncDecision::Unknown
    );
}

#[test]
fn compare_treats_directories_as_same_and_mixed_kinds_as_mismatch() {
    let dir = Object::Branch {
        name: "d".to_string(),
        id: ObjectId::from("d"),
        meta: Metadata::new(),
        children: None,
    };
    assert_eq!(dir.compare(&dir.clone()), SyncDecision::Same);
    assert_eq!(dir.compare(&Object::root()), SyncDecision::Same);
    assert_eq!(dir.compare(&leaf_with(1, None)), SyncDecision::KindMismatch);
    assert_eq!(leaf_with(1, None).compare(&dir), SyncDecision::KindMismatch);
}

fn leaf_with_hash(size: u64, modified: Option<i64>, hash: Option<&str>) -> Object {
    let mut object = leaf_with(size, modified);
    if let Some(hash) = hash {
        let mut meta = object.get_meta().unwrap();
        meta.set_content_hash(hash.to_string());
        object.set_meta(meta);
    }
    object
}

const HASH_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HASH_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

#[test]
fn compare_equal_content_hashes_are_same_despite_different_timestamps_or_size() {
    // Same content, different mtime: no false conflict and no wasted copy.
    assert_eq!(
        leaf_with_hash(5, Some(200), Some(HASH_A)).compare(&leaf_with_hash(
            5,
            Some(100),
            Some(HASH_A)
        )),
        SyncDecision::Same
    );
    // Equal hashes win over differing size, content type and extra metadata too.
    let mut other = leaf_with_hash(9, Some(50), Some(HASH_A));
    let mut meta = other.get_meta().unwrap();
    meta.set_content_type("text/plain".to_string());
    meta.add_extra("k".to_string(), "v".to_string());
    other.set_meta(meta);
    assert_eq!(
        leaf_with_hash(5, Some(200), Some(HASH_A)).compare(&other),
        SyncDecision::Same
    );
}

#[test]
fn compare_unequal_content_hashes_fall_back_to_timestamps() {
    // Different content with the same mtime is not Same; sync copies instead of skipping.
    assert_eq!(
        leaf_with_hash(5, Some(100), Some(HASH_A)).compare(&leaf_with_hash(
            5,
            Some(100),
            Some(HASH_B)
        )),
        SyncDecision::Unknown
    );
    assert_eq!(
        leaf_with_hash(5, Some(200), Some(HASH_A)).compare(&leaf_with_hash(
            5,
            Some(100),
            Some(HASH_B)
        )),
        SyncDecision::SourceNewer
    );
    assert_eq!(
        leaf_with_hash(5, Some(100), Some(HASH_A)).compare(&leaf_with_hash(
            5,
            Some(200),
            Some(HASH_B)
        )),
        SyncDecision::DestNewer
    );
    assert_eq!(
        leaf_with_hash(5, None, Some(HASH_A)).compare(&leaf_with_hash(5, None, Some(HASH_B))),
        SyncDecision::Unknown
    );
}

#[test]
fn compare_with_one_missing_content_hash_uses_the_old_metadata_rule() {
    // Metadata equal => Same even though only one side knows the content hash.
    assert_eq!(
        leaf_with_hash(5, Some(100), Some(HASH_A)).compare(&leaf_with(5, Some(100))),
        SyncDecision::Same
    );
    // Metadata differs => mtime still decides.
    assert_eq!(
        leaf_with_hash(5, Some(200), Some(HASH_A)).compare(&leaf_with(5, Some(100))),
        SyncDecision::SourceNewer
    );
    assert_eq!(
        leaf_with(5, Some(100)).compare(&leaf_with_hash(5, Some(200), Some(HASH_A))),
        SyncDecision::DestNewer
    );
}

#[test]
fn compare_ignores_the_symlink_marker_when_both_sides_lack_content_hashes() {
    // Pushing an fs vault's symlinked file to a hashless destination (e.g. crypt) compares
    // metadata only; the local marker is not part of the content and must not make it look new.
    let plain = leaf_with(5, Some(100));
    let mut link_meta = plain.get_meta().unwrap();
    link_meta.add_extra(META_SYMLINK.to_string(), "true".to_string());
    let mut link = plain.clone();
    link.set_meta(link_meta);
    assert_eq!(link.compare(&plain), SyncDecision::Same);
    assert_eq!(plain.compare(&link), SyncDecision::Same);

    // Other extra keys still take part in the comparison.
    let mut other_meta = plain.get_meta().unwrap();
    other_meta.add_extra("checksum".to_string(), "abc".to_string());
    let mut other = plain.clone();
    other.set_meta(other_meta);
    assert_ne!(plain.compare(&other), SyncDecision::Same);
}

#[test]
fn compare_never_uses_hash_for_directories_or_kind_mismatch() {
    let dir = Object::Branch {
        name: "d".to_string(),
        id: ObjectId::from("d"),
        meta: Metadata::new(),
        children: None,
    };
    let mut dir_meta = dir.get_meta().unwrap();
    dir_meta.set_content_hash(HASH_A.to_string());
    let mut hashed_dir = dir.clone();
    hashed_dir.set_meta(dir_meta);
    assert_eq!(
        hashed_dir.compare(&leaf_with_hash(5, Some(200), Some(HASH_A))),
        SyncDecision::KindMismatch
    );
    assert_eq!(hashed_dir.compare(&dir), SyncDecision::Same);
}

#[test]
fn metadata_json_without_content_hash_still_deserializes_and_none_is_omitted() {
    let old: Metadata =
        serde_json::from_str(r#"{"size":5,"content_type":null,"modified":null,"extra":{}}"#)
            .unwrap();
    assert_eq!(old.size, Some(5));
    assert_eq!(old.content_hash, None);
    assert!(
        !serde_json::to_string(&old)
            .unwrap()
            .contains("content_hash")
    );

    let mut with_hash = old.clone();
    with_hash.set_content_hash(HASH_A.to_string());
    let json = serde_json::to_string(&with_hash).unwrap();
    let round_trip: Metadata = serde_json::from_str(&json).unwrap();
    assert_eq!(round_trip.content_hash.as_deref(), Some(HASH_A));
}

#[test]
fn set_meta_replaces_metadata_and_ignores_root() {
    let mut object = leaf_with(1, None);
    let mut meta = Metadata::new();
    meta.set_size(42);
    object.set_meta(meta);
    assert_eq!(object.get_meta().unwrap().size, Some(42));

    let mut root = Object::root();
    root.set_meta(Metadata::new());
    assert!(root.get_meta().is_none());
}

#[test]
fn agrees_with_compares_each_field_only_when_both_sides_have_it() {
    let mut before = Metadata::new();
    before
        .set_size(5)
        .set_modified(chrono::DateTime::from_timestamp(100, 0).unwrap())
        .set_content_hash(HASH_A.to_string());

    // Missing fields on either side are unknown, not differences.
    assert!(before.agrees_with(&Metadata::new()));
    let mut only_size = Metadata::new();
    only_size.set_size(5);
    assert!(before.agrees_with(&only_size));
    assert!(only_size.agrees_with(&before));

    let mut different_size = only_size.clone();
    different_size.set_size(6);
    assert!(!before.agrees_with(&different_size));

    let mut different_time = Metadata::new();
    different_time.set_modified(chrono::DateTime::from_timestamp(200, 0).unwrap());
    assert!(!before.agrees_with(&different_time));

    let mut different_hash = Metadata::new();
    different_hash.set_content_hash(HASH_B.to_string());
    assert!(!before.agrees_with(&different_hash));

    // Content type and extra keys are not part of this agreement check.
    let mut other_fields = before.clone();
    other_fields.set_content_type("text/plain".to_string());
    other_fields.add_extra("k".to_string(), "v".to_string());
    assert!(before.agrees_with(&other_fields));
}

#[test]
fn refreshed_takes_fresh_metadata_when_the_file_changed() {
    let mut listed_meta = Metadata::new();
    listed_meta
        .set_size(4)
        .set_modified(chrono::DateTime::from_timestamp(100, 0).unwrap())
        .set_content_hash(HASH_A.to_string())
        .add_extra("listed-only".to_string(), "stale".to_string());
    let listed = Object::Leaf {
        name: "listed-name".to_string(),
        id: ObjectId::from("listed-id"),
        meta: listed_meta,
    };

    // Fresh metadata disagrees on size and has no modification time: a stale time must not be
    // filled in beside the new bytes.
    let mut fresh_meta = Metadata::new();
    fresh_meta.set_size(9).set_content_hash(HASH_B.to_string());
    let fresh = Object::Leaf {
        name: "fresh-name".to_string(),
        id: ObjectId::from("fresh-id"),
        meta: fresh_meta,
    };

    let refreshed = listed.refreshed(fresh);
    assert_eq!(refreshed.get_name(), "listed-name");
    assert_eq!(refreshed.get_id().as_str(), "listed-id");
    let meta = refreshed.get_meta().unwrap();
    assert_eq!(meta.size, Some(9));
    assert_eq!(meta.modified, None);
    assert_eq!(meta.content_hash.as_deref(), Some(HASH_B));
    assert!(!meta.extra.contains_key("listed-only"));
}

#[test]
fn refreshed_fills_fields_the_fresh_read_omitted_when_metadata_agrees() {
    let mut listed_meta = Metadata::new();
    listed_meta
        .set_size(5)
        .set_content_type("text/plain".to_string())
        .set_modified(chrono::DateTime::from_timestamp(100, 0).unwrap())
        .set_content_hash(HASH_A.to_string())
        .add_extra("k".to_string(), "from-listing".to_string())
        .add_extra("only-listed".to_string(), "keep".to_string())
        .add_extra(META_SYMLINK.to_string(), "true".to_string());
    let listed = Object::Leaf {
        name: "listed-name".to_string(),
        id: ObjectId::from("listed-id"),
        meta: listed_meta,
    };

    let mut fresh_meta = Metadata::new();
    fresh_meta
        .set_size(5)
        .add_extra("k".to_string(), "from-fresh".to_string());
    let fresh = Object::Leaf {
        name: "fresh-name".to_string(),
        id: ObjectId::from("fresh-id"),
        meta: fresh_meta,
    };

    let refreshed = listed.refreshed(fresh);
    assert_eq!(refreshed.get_name(), "listed-name");
    assert_eq!(refreshed.get_id().as_str(), "listed-id");
    let meta = refreshed.get_meta().unwrap();
    assert_eq!(meta.size, Some(5));
    assert_eq!(meta.content_type.as_deref(), Some("text/plain"));
    assert_eq!(meta.modified, chrono::DateTime::from_timestamp(100, 0));
    assert_eq!(
        meta.content_hash, None,
        "a hash the fresh read didn't confirm may be stale"
    );
    assert_eq!(meta.extra.get("k").map(String::as_str), Some("from-fresh"));
    assert_eq!(
        meta.extra.get("only-listed").map(String::as_str),
        Some("keep")
    );
    assert!(!meta.extra.contains_key(META_SYMLINK));
}

#[test]
fn refreshed_uses_the_fresh_object_under_the_listed_name_when_kind_changes() {
    let listed = Object::Leaf {
        name: "notes".to_string(),
        id: ObjectId::from("notes-id"),
        meta: Metadata::new(),
    };
    let fresh = Object::Branch {
        name: "something-else".to_string(),
        id: ObjectId::from("fresh-dir-id"),
        meta: Metadata::new(),
        children: None,
    };

    let refreshed = listed.refreshed(fresh);
    assert!(matches!(refreshed, Object::Branch { .. }));
    assert_eq!(refreshed.get_name(), "notes");
    assert_eq!(refreshed.get_id().as_str(), "fresh-dir-id");
}
