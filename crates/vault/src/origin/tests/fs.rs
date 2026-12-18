use super::*;
use tempfile::tempdir;

fn origin_at(root: PathBuf) -> OriginFileSystem {
    OriginFileSystem { root }
}

#[tokio::test]
async fn get_returns_not_found_for_missing_path() {
    let dir = tempdir().unwrap();
    let origin = origin_at(dir.path().to_path_buf());
    let result = origin.get(&ObjectId::from("missing")).await;
    assert!(matches!(result, Err(VaultError::NotFound(_))));
}

#[tokio::test]
async fn get_returns_leaf_for_file() {
    let dir = tempdir().unwrap();
    tokio::fs::write(dir.path().join("file.txt"), b"content")
        .await
        .unwrap();
    let origin = origin_at(dir.path().to_path_buf());

    let object = origin.get(&ObjectId::from("file.txt")).await.unwrap();
    match object {
        Object::Leaf { name, id, meta } => {
            assert_eq!(name, "file.txt");
            assert_eq!(id.as_str(), "file.txt");
            assert_eq!(meta.size, Some(7));
        }
        _ => panic!("expected leaf"),
    }
}

#[tokio::test]
#[cfg(unix)]
async fn get_returns_leaf_for_dangling_symlink_instead_of_erroring() {
    let dir = tempdir().unwrap();
    tokio::fs::symlink(dir.path().join("does-not-exist"), dir.path().join("broken"))
        .await
        .unwrap();
    let origin = origin_at(dir.path().to_path_buf());

    let object = origin.get(&ObjectId::from("broken")).await.unwrap();
    assert!(matches!(object, Object::Leaf { .. }));
}

#[tokio::test]
#[cfg(unix)]
async fn list_includes_dangling_symlinks_instead_of_erroring() {
    let dir = tempdir().unwrap();
    tokio::fs::symlink(dir.path().join("does-not-exist"), dir.path().join("broken"))
        .await
        .unwrap();
    let origin = origin_at(dir.path().to_path_buf());

    let objects = origin.list(&ObjectId::from("/")).await.unwrap();
    assert_eq!(objects.len(), 1);
    assert_eq!(objects[0].get_name(), "broken");
}

#[tokio::test]
async fn get_returns_branch_for_directory() {
    let dir = tempdir().unwrap();
    tokio::fs::create_dir(dir.path().join("sub")).await.unwrap();
    let origin = origin_at(dir.path().to_path_buf());

    let object = origin.get(&ObjectId::from("sub")).await.unwrap();
    assert!(matches!(object, Object::Branch { .. }));
}

#[tokio::test]
async fn list_returns_all_directory_entries() {
    let dir = tempdir().unwrap();
    tokio::fs::write(dir.path().join("a.txt"), b"a")
        .await
        .unwrap();
    tokio::fs::write(dir.path().join("b.txt"), b"bb")
        .await
        .unwrap();
    let origin = origin_at(dir.path().to_path_buf());

    let mut objects = origin.list(&ObjectId::from("")).await.unwrap();
    objects.sort_by_key(|o| o.get_name());

    assert_eq!(objects.len(), 2);
    assert_eq!(objects[0].get_name(), "a.txt");
    assert_eq!(objects[1].get_name(), "b.txt");
}

#[tokio::test]
async fn list_with_root_id_lists_vault_root_not_filesystem_root() {
    let dir = tempdir().unwrap();
    tokio::fs::write(dir.path().join("a.txt"), b"a")
        .await
        .unwrap();
    let origin = origin_at(dir.path().to_path_buf());

    let objects = origin.list(&ObjectId::from("/")).await.unwrap();

    assert_eq!(objects.len(), 1);
    assert_eq!(objects[0].get_name(), "a.txt");
}

#[tokio::test]
async fn list_returns_not_found_for_missing_directory() {
    let dir = tempdir().unwrap();
    let origin = origin_at(dir.path().to_path_buf());
    let result = origin.list(&ObjectId::from("missing")).await;
    assert!(matches!(result, Err(VaultError::NotFound(_))));
}

#[tokio::test]
async fn fetch_streams_file_contents() {
    let dir = tempdir().unwrap();
    tokio::fs::write(dir.path().join("file.txt"), b"hello world")
        .await
        .unwrap();
    let origin = origin_at(dir.path().to_path_buf());

    let mut stream = origin.fetch(&ObjectId::from("file.txt")).await.unwrap();
    let mut collected = Vec::new();
    while let Some(chunk) = stream.next().await {
        collected.extend_from_slice(&chunk.unwrap());
    }
    assert_eq!(collected, b"hello world");
}

#[tokio::test]
async fn fetch_returns_not_found_for_missing_file() {
    let dir = tempdir().unwrap();
    let origin = origin_at(dir.path().to_path_buf());
    let result = origin.fetch(&ObjectId::from("missing")).await;
    assert!(matches!(result, Err(VaultError::NotFound(_))));
}

#[tokio::test]
async fn put_creates_file_for_leaf() {
    let dir = tempdir().unwrap();
    let origin = origin_at(dir.path().to_path_buf());
    let mut object = Object::Leaf {
        name: "file.txt".to_string(),
        id: ObjectId::from("file.txt"),
        meta: Metadata::new(),
    };
    origin.put(&mut object, &ObjectId::from("")).await.unwrap();
    assert!(dir.path().join("file.txt").is_file());
}

#[tokio::test]
async fn put_creates_directory_for_branch() {
    let dir = tempdir().unwrap();
    let origin = origin_at(dir.path().to_path_buf());
    let mut object = Object::Branch {
        name: "sub".to_string(),
        id: ObjectId::from("sub"),
        meta: Metadata::new(),
        children: None,
    };
    origin.put(&mut object, &ObjectId::from("")).await.unwrap();
    assert!(dir.path().join("sub").is_dir());
}

#[tokio::test]
async fn put_rejects_root_object() {
    let dir = tempdir().unwrap();
    let origin = origin_at(dir.path().to_path_buf());
    let mut object = Object::root();
    let result = origin.put(&mut object, &ObjectId::from("")).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn send_writes_stream_to_file() {
    use futures::stream;

    let dir = tempdir().unwrap();
    let origin = origin_at(dir.path().to_path_buf());
    let object = Object::Leaf {
        name: "file.txt".to_string(),
        id: ObjectId::from("file.txt"),
        meta: Metadata::new(),
    };
    let payload: ByteStream = Box::pin(stream::iter(vec![
        Ok(bytes::Bytes::from_static(b"hello ")),
        Ok(bytes::Bytes::from_static(b"world")),
    ]));

    origin.send(&object, payload).await.unwrap();

    let contents = tokio::fs::read(dir.path().join("file.txt")).await.unwrap();
    assert_eq!(contents, b"hello world");
}

#[tokio::test]
async fn delete_removes_file() {
    let dir = tempdir().unwrap();
    tokio::fs::write(dir.path().join("file.txt"), b"x")
        .await
        .unwrap();
    let origin = origin_at(dir.path().to_path_buf());

    origin.delete(&ObjectId::from("file.txt")).await.unwrap();
    assert!(!dir.path().join("file.txt").exists());
}

#[tokio::test]
async fn delete_removes_directory_recursively() {
    let dir = tempdir().unwrap();
    tokio::fs::create_dir(dir.path().join("sub")).await.unwrap();
    tokio::fs::write(dir.path().join("sub/file.txt"), b"x")
        .await
        .unwrap();
    let origin = origin_at(dir.path().to_path_buf());

    origin.delete(&ObjectId::from("sub")).await.unwrap();
    assert!(!dir.path().join("sub").exists());
}

#[tokio::test]
async fn delete_returns_not_found_for_missing_path() {
    let dir = tempdir().unwrap();
    let origin = origin_at(dir.path().to_path_buf());
    let result = origin.delete(&ObjectId::from("missing")).await;
    assert!(matches!(result, Err(VaultError::NotFound(_))));
}

#[tokio::test]
async fn send_failure_leaves_existing_file_untouched() {
    use futures::stream;

    let dir = tempdir().unwrap();
    tokio::fs::write(dir.path().join("file.txt"), b"original")
        .await
        .unwrap();
    let origin = origin_at(dir.path().to_path_buf());
    let object = Object::Leaf {
        name: "file.txt".to_string(),
        id: ObjectId::from("file.txt"),
        meta: Metadata::new(),
    };
    let payload: ByteStream = Box::pin(stream::iter(vec![
        Ok(bytes::Bytes::from_static(b"partial ")),
        Err(VaultError::OriginError("boom".to_string())),
    ]));

    assert!(origin.send(&object, payload).await.is_err());

    let contents = tokio::fs::read(dir.path().join("file.txt")).await.unwrap();
    assert_eq!(contents, b"original");
    // No temp file left behind.
    let mut entries = tokio::fs::read_dir(dir.path()).await.unwrap();
    let mut names = Vec::new();
    while let Some(e) = entries.next_entry().await.unwrap() {
        names.push(e.file_name().to_string_lossy().into_owned());
    }
    assert_eq!(names, vec!["file.txt".to_string()]);
}

#[tokio::test]
async fn send_overwrites_existing_file() {
    use futures::stream;

    let dir = tempdir().unwrap();
    tokio::fs::write(dir.path().join("file.txt"), b"a much longer original")
        .await
        .unwrap();
    let origin = origin_at(dir.path().to_path_buf());
    let object = Object::Leaf {
        name: "file.txt".to_string(),
        id: ObjectId::from("file.txt"),
        meta: Metadata::new(),
    };
    let payload: ByteStream = Box::pin(stream::iter(vec![Ok(bytes::Bytes::from_static(b"new"))]));

    origin.send(&object, payload).await.unwrap();

    let contents = tokio::fs::read(dir.path().join("file.txt")).await.unwrap();
    assert_eq!(contents, b"new");
}

#[tokio::test]
async fn list_hides_in_flight_temp_files() {
    let dir = tempdir().unwrap();
    tokio::fs::write(dir.path().join("a.txt"), b"x")
        .await
        .unwrap();
    tokio::fs::write(dir.path().join(format!("{TEMP_PREFIX}a.txt.1-0")), b"y")
        .await
        .unwrap();
    let origin = origin_at(dir.path().to_path_buf());

    let objects = origin.list(&ObjectId::from("")).await.unwrap();
    assert_eq!(objects.len(), 1);
    assert_eq!(objects[0].get_name(), "a.txt");
}

#[tokio::test]
async fn put_does_not_truncate_existing_file() {
    let dir = tempdir().unwrap();
    tokio::fs::write(dir.path().join("file.txt"), b"keep me")
        .await
        .unwrap();
    let origin = origin_at(dir.path().to_path_buf());
    let mut object = Object::Leaf {
        name: "file.txt".to_string(),
        id: ObjectId::from("file.txt"),
        meta: Metadata::new(),
    };

    origin.put(&mut object, &ObjectId::from("")).await.unwrap();

    let contents = tokio::fs::read(dir.path().join("file.txt")).await.unwrap();
    assert_eq!(contents, b"keep me");
}

// --- regressions: hostile names and ids can't leave the root ---

#[tokio::test]
async fn put_rejects_names_that_escape_the_destination() {
    let outer = tempdir().unwrap();
    let root = outer.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    let origin = origin_at(root.clone());

    let absolute = outer.path().join("abs").to_string_lossy().into_owned();
    for name in ["../escaped.txt", "a/b", "..", "", absolute.as_str()] {
        for mut object in [
            Object::Leaf {
                name: name.to_string(),
                id: ObjectId::from("x"),
                meta: Metadata::new(),
            },
            Object::Branch {
                name: name.to_string(),
                id: ObjectId::from("x"),
                meta: Metadata::new(),
                children: None,
            },
        ] {
            let result = origin.put(&mut object, &ObjectId::from("")).await;
            assert!(
                matches!(result, Err(VaultError::InvalidName(_))),
                "{name:?}: {result:?}"
            );
        }
    }
    assert!(!outer.path().join("escaped.txt").exists());
    assert!(!outer.path().join("abs").exists());
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
}

#[tokio::test]
async fn every_operation_rejects_ids_that_escape_the_root() {
    use futures::stream;

    let outer = tempdir().unwrap();
    let root = outer.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(outer.path().join("secret.txt"), b"secret").unwrap();
    let origin = origin_at(root);

    for raw in [
        "../secret.txt",
        "/../secret.txt",
        "a/../../secret.txt",
        "//etc/passwd",
        "a\0b",
    ] {
        let id = ObjectId::from(raw);
        let invalid = |r: &VaultResult<_>| matches!(r, Err(VaultError::InvalidId(_)));

        assert!(invalid(&origin.get(&id).await.map(|_| ())), "get {raw:?}");
        assert!(invalid(&origin.list(&id).await.map(|_| ())), "list {raw:?}");
        assert!(
            invalid(&origin.fetch(&id).await.map(|_| ())),
            "fetch {raw:?}"
        );
        assert!(invalid(&origin.delete(&id).await), "delete {raw:?}");
        let mut object = Object::Leaf {
            name: "x".to_string(),
            id: id.clone(),
            meta: Metadata::new(),
        };
        assert!(
            invalid(&origin.put(&mut object, &id).await.map(|_| ())),
            "put into {raw:?}"
        );
        let payload: ByteStream =
            Box::pin(stream::iter(vec![Ok(bytes::Bytes::from_static(b"pwned"))]));
        assert!(
            invalid(&origin.send(&object, payload).await),
            "send {raw:?}"
        );
    }
    assert_eq!(
        std::fs::read(outer.path().join("secret.txt")).unwrap(),
        b"secret"
    );
}

#[tokio::test]
async fn ids_with_dot_segments_inside_the_root_still_work() {
    let dir = tempdir().unwrap();
    std::fs::create_dir(dir.path().join("docs")).unwrap();
    std::fs::write(dir.path().join("docs/a.txt"), b"x").unwrap();
    let origin = origin_at(dir.path().to_path_buf());

    for raw in ["docs/a.txt", "/docs/a.txt", "./docs/a.txt", "docs/./a.txt"] {
        assert!(origin.get(&ObjectId::from(raw)).await.is_ok(), "{raw:?}");
    }
}

// --- rename ---

#[tokio::test]
async fn rename_moves_a_file_and_replaces_an_existing_file_atomically() {
    let dir = tempdir().unwrap();
    std::fs::create_dir(dir.path().join("dst")).unwrap();
    std::fs::write(dir.path().join("a.txt"), b"new").unwrap();
    std::fs::write(dir.path().join("dst/b.txt"), b"old").unwrap();
    let origin = origin_at(dir.path().to_path_buf());

    let moved = origin
        .rename(&ObjectId::from("a.txt"), &ObjectId::from("dst"), "b.txt")
        .await
        .unwrap();
    assert_eq!(moved.get_id().as_str(), "dst/b.txt");
    assert!(!dir.path().join("a.txt").exists());
    assert_eq!(std::fs::read(dir.path().join("dst/b.txt")).unwrap(), b"new");
}

#[tokio::test]
async fn rename_refuses_to_replace_or_create_a_directory_over_something() {
    let dir = tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("d1")).unwrap();
    std::fs::create_dir_all(dir.path().join("d2")).unwrap();
    std::fs::write(dir.path().join("f"), b"x").unwrap();
    let origin = origin_at(dir.path().to_path_buf());
    let root = ObjectId::from("");

    // dir over (empty) dir, file over dir, dir over file
    assert!(
        origin
            .rename(&ObjectId::from("d1"), &root, "d2")
            .await
            .is_err()
    );
    assert!(
        origin
            .rename(&ObjectId::from("f"), &root, "d2")
            .await
            .is_err()
    );
    assert!(
        origin
            .rename(&ObjectId::from("d1"), &root, "f")
            .await
            .is_err()
    );
    assert!(dir.path().join("d1").is_dir() && dir.path().join("d2").is_dir());
    assert_eq!(std::fs::read(dir.path().join("f")).unwrap(), b"x");
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
#[tokio::test]
async fn rename_can_change_only_the_case_of_a_directory() {
    let dir = tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("Docs/sub")).unwrap();
    std::fs::write(dir.path().join("Docs/sub/a.txt"), b"x").unwrap();
    let origin = origin_at(dir.path().to_path_buf());
    let root = ObjectId::from("");

    let moved = origin
        .rename(&ObjectId::from("Docs"), &root, "docs")
        .await
        .unwrap();
    assert_eq!(moved.get_name(), "docs");
    assert_eq!(
        std::fs::read(dir.path().join("docs/sub/a.txt")).unwrap(),
        b"x"
    );
    // The directory entry itself now has the new spelling, not just the object wrapper.
    let names: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["docs"]);
}

#[tokio::test]
async fn rename_rejects_bad_names_missing_sources_moves_into_itself_and_the_root() {
    let dir = tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("d/sub")).unwrap();
    let origin = origin_at(dir.path().to_path_buf());
    let root = ObjectId::from("");

    assert!(matches!(
        origin.rename(&ObjectId::from("d"), &root, "../out").await,
        Err(VaultError::InvalidName(_))
    ));
    assert!(matches!(
        origin.rename(&ObjectId::from("missing"), &root, "x").await,
        Err(VaultError::NotFound(_))
    ));
    assert!(
        origin
            .rename(&ObjectId::from("d"), &ObjectId::from("d/sub"), "d")
            .await
            .is_err()
    );
    assert!(origin.rename(&root, &root, "x").await.is_err());
    assert!(dir.path().join("d/sub").is_dir());
}

// --- regressions: symlinks can't lead out of the root ---

#[cfg(unix)]
fn vault_with_escaping_links() -> (tempfile::TempDir, std::path::PathBuf, OriginFileSystem) {
    let outer = tempdir().unwrap();
    let root = outer.path().join("vault");
    let outside = outer.path().join("outside");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), b"secret").unwrap();
    std::fs::create_dir(root.join("inner")).unwrap();
    std::fs::write(root.join("inner/ok.txt"), b"fine").unwrap();
    std::os::unix::fs::symlink(&outside, root.join("out")).unwrap();
    std::os::unix::fs::symlink(outside.join("secret.txt"), root.join("secret-link")).unwrap();
    std::os::unix::fs::symlink(outside.join("new.txt"), root.join("dangling")).unwrap();
    std::os::unix::fs::symlink(root.join("inner"), root.join("in-link")).unwrap();
    let origin = origin_at(root);
    (outer, outside, origin)
}

#[cfg(unix)]
#[tokio::test]
async fn operations_through_a_symlink_out_of_the_root_are_refused() {
    use futures::stream;
    let (_outer, outside, origin) = vault_with_escaping_links();
    let invalid = |r: VaultResult<()>| matches!(r, Err(VaultError::InvalidId(_)));
    let id = |raw: &str| ObjectId::from(raw);

    assert!(invalid(origin.fetch(&id("secret-link")).await.map(|_| ())));
    assert!(invalid(
        origin.fetch(&id("out/secret.txt")).await.map(|_| ())
    ));
    assert!(invalid(origin.list(&id("out")).await.map(|_| ())));
    assert!(invalid(origin.get(&id("out/secret.txt")).await.map(|_| ())));
    assert!(invalid(origin.delete(&id("out/secret.txt")).await));
    let payload: ByteStream = Box::pin(stream::iter(vec![Ok(bytes::Bytes::from_static(b"x"))]));
    let target = Object::Leaf {
        name: "secret.txt".to_string(),
        id: id("out/secret.txt"),
        meta: Metadata::new(),
    };
    assert!(invalid(origin.send(&target, payload).await));
    for (dest, name) in [("out", "new.txt"), ("", "dangling")] {
        let mut object = Object::Leaf {
            name: name.to_string(),
            id: id("x"),
            meta: Metadata::new(),
        };
        assert!(
            invalid(origin.put(&mut object, &id(dest)).await.map(|_| ())),
            "put {dest}/{name}"
        );
    }
    assert!(invalid(
        origin
            .rename(&id("out/secret.txt"), &id(""), "got.txt")
            .await
            .map(|_| ())
    ));

    assert_eq!(
        std::fs::read(outside.join("secret.txt")).unwrap(),
        b"secret"
    );
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn symlinks_that_stay_inside_and_the_links_themselves_still_work() {
    let (_outer, outside, origin) = vault_with_escaping_links();
    // Listing the root still shows every link, escaping and dangling ones included.
    let names: std::collections::HashSet<String> = origin
        .list(&ObjectId::from(""))
        .await
        .unwrap()
        .iter()
        .map(|o| o.get_name())
        .collect();
    for name in ["out", "secret-link", "dangling", "in-link", "inner"] {
        assert!(names.contains(name), "{name} missing from {names:?}");
    }
    // A link pointing inside the vault is followed as before.
    let mut fetched = Vec::new();
    let mut stream = origin
        .fetch(&ObjectId::from("in-link/ok.txt"))
        .await
        .unwrap();
    while let Some(chunk) = stream.next().await {
        fetched.extend_from_slice(&chunk.unwrap());
    }
    assert_eq!(fetched, b"fine");
    // Deleting an escaping link removes the link, never what it points at.
    origin.delete(&ObjectId::from("out")).await.unwrap();
    assert_eq!(
        std::fs::read(outside.join("secret.txt")).unwrap(),
        b"secret"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn delete_removes_a_dangling_symlink_without_erroring() {
    let dir = tempdir().unwrap();
    let link = dir.path().join("broken");
    std::os::unix::fs::symlink(dir.path().join("does-not-exist"), &link).unwrap();
    let origin = origin_at(dir.path().to_path_buf());

    origin.delete(&ObjectId::from("broken")).await.unwrap();

    assert!(std::fs::symlink_metadata(&link).is_err());
    assert!(!dir.path().join("does-not-exist").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn delete_removes_a_folder_symlink_but_keeps_the_folder_and_its_file() {
    let dir = tempdir().unwrap();
    let target = dir.path().join("target");
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join("file.txt"), b"keep").unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let origin = origin_at(dir.path().to_path_buf());

    origin.delete(&ObjectId::from("link")).await.unwrap();

    assert!(std::fs::symlink_metadata(&link).is_err());
    assert_eq!(std::fs::read(target.join("file.txt")).unwrap(), b"keep");
}

#[cfg(unix)]
#[tokio::test]
async fn get_describes_an_escaping_symlink_as_itself_not_its_target() {
    let (_outer, _outside, origin) = vault_with_escaping_links();
    // `out` points at a directory outside the root: it must not look like a directory to walk.
    let out = origin.get(&ObjectId::from("out")).await.unwrap();
    assert!(matches!(out, Object::Leaf { .. }), "{out:?}");
    // `secret-link` points at a 6-byte file outside; its own size is the link's, not 6.
    let link = origin.get(&ObjectId::from("secret-link")).await.unwrap();
    assert_ne!(link.get_meta().unwrap().size, Some(6));
    // A link that stays inside is still described by its target.
    let inside = origin.get(&ObjectId::from("in-link")).await.unwrap();
    assert!(matches!(inside, Object::Branch { .. }), "{inside:?}");
}

#[cfg(unix)]
#[tokio::test]
async fn get_and_list_mark_symlinks_with_the_metadata_flag_but_not_regular_entries() {
    let dir = tempdir().unwrap();
    std::fs::create_dir(dir.path().join("real")).unwrap();
    std::fs::write(dir.path().join("real/file.txt"), b"content").unwrap();
    std::fs::write(dir.path().join("plain.txt"), b"plain").unwrap();
    std::os::unix::fs::symlink(dir.path().join("real"), dir.path().join("link")).unwrap();
    let origin = origin_at(dir.path().to_path_buf());
    let flag = |object: &Object| {
        object
            .get_meta()
            .unwrap()
            .extra
            .get(crate::object::META_SYMLINK)
            .cloned()
    };

    // The link is still followed to its directory target, but its metadata says it is a link.
    let link = origin.get(&ObjectId::from("link")).await.unwrap();
    assert!(matches!(link, Object::Branch { .. }), "{link:?}");
    assert_eq!(flag(&link), Some("true".to_string()));
    assert_eq!(
        flag(&origin.get(&ObjectId::from("plain.txt")).await.unwrap()),
        None
    );
    assert_eq!(
        flag(&origin.get(&ObjectId::from("real")).await.unwrap()),
        None
    );

    let listed = origin.list(&ObjectId::from("")).await.unwrap();
    let by_name = |name: &str| {
        listed
            .iter()
            .find(|object| object.get_name() == name)
            .unwrap()
    };
    assert_eq!(flag(by_name("link")), Some("true".to_string()));
    assert_eq!(flag(by_name("plain.txt")), None);
    assert_eq!(flag(by_name("real")), None);
}

// --- content-hash sidecar cache ---

use crate::content_hash::sha256_hex;

fn sidecar_for(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    dir.join(format!(".nimbus-hash.{name}"))
}

fn stream_chunks(chunks: &[&'static [u8]]) -> ByteStream {
    Box::pin(futures::stream::iter(
        chunks
            .iter()
            .map(|chunk| Ok(bytes::Bytes::from_static(chunk)))
            .collect::<Vec<_>>(),
    ))
}

#[tokio::test]
async fn send_records_the_content_hash_and_get_and_list_expose_it() {
    let dir = tempdir().unwrap();
    let origin = origin_at(dir.path().to_path_buf());
    let mut object = Object::Leaf {
        name: "file.txt".to_string(),
        id: ObjectId::from("file.txt"),
        meta: Metadata::new(),
    };
    origin.put(&mut object, &ObjectId::from("")).await.unwrap();
    origin
        .send(&object, stream_chunks(&[b"hello", b" ", b"world"]))
        .await
        .unwrap();

    let expected = sha256_hex(b"hello world");
    let got = origin.get(&ObjectId::from("file.txt")).await.unwrap();
    assert_eq!(
        got.get_meta().unwrap().content_hash.as_deref(),
        Some(expected.as_str())
    );

    let listed = origin.list(&ObjectId::from("")).await.unwrap();
    assert_eq!(listed.len(), 1, "the sidecar must stay hidden: {listed:?}");
    assert_eq!(
        listed[0].get_meta().unwrap().content_hash.as_deref(),
        Some(expected.as_str())
    );
    assert!(sidecar_for(dir.path(), "file.txt").is_file());

    // Directories carry no content hash.
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    let branch = origin.get(&ObjectId::from("sub")).await.unwrap();
    assert!(matches!(branch, Object::Branch { .. }));
    assert_eq!(branch.get_meta().unwrap().content_hash, None);
}

#[tokio::test]
async fn a_pre_existing_file_is_hashed_lazily_by_get_and_list() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), b"lazy").unwrap();
    let origin = origin_at(dir.path().to_path_buf());
    assert!(!sidecar_for(dir.path(), "a.txt").exists());

    let got = origin.get(&ObjectId::from("a.txt")).await.unwrap();
    assert_eq!(
        got.get_meta().unwrap().content_hash.as_deref(),
        Some(sha256_hex(b"lazy").as_str())
    );
    assert!(sidecar_for(dir.path(), "a.txt").is_file());

    std::fs::write(dir.path().join("b.txt"), b"other").unwrap();
    let listed = origin.list(&ObjectId::from("")).await.unwrap();
    let b = listed.iter().find(|o| o.get_name() == "b.txt").unwrap();
    assert_eq!(
        b.get_meta().unwrap().content_hash.as_deref(),
        Some(sha256_hex(b"other").as_str())
    );
}

#[cfg(unix)]
#[tokio::test]
async fn an_external_edit_with_the_same_size_and_mtime_invalidates_the_cached_hash() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("a.txt");
    std::fs::write(&path, b"aaaa").unwrap();
    let origin = origin_at(dir.path().to_path_buf());
    let before = origin.get(&ObjectId::from("a.txt")).await.unwrap();
    assert_eq!(
        before.get_meta().unwrap().content_hash.as_deref(),
        Some(sha256_hex(b"aaaa").as_str())
    );
    let original_mtime = std::fs::metadata(&path).unwrap().modified().unwrap();

    // Same length, different bytes, original mtime restored: ctime still changes.
    std::fs::write(&path, b"bbbb").unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(original_mtime)
        .unwrap();
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        original_mtime
    );

    let after = origin.get(&ObjectId::from("a.txt")).await.unwrap();
    assert_eq!(
        after.get_meta().unwrap().content_hash.as_deref(),
        Some(sha256_hex(b"bbbb").as_str())
    );
}

#[tokio::test]
async fn rename_keeps_the_content_hash_and_delete_removes_the_sidecar() {
    let dir = tempdir().unwrap();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    let origin = origin_at(dir.path().to_path_buf());
    let mut object = Object::Leaf {
        name: "a.txt".to_string(),
        id: ObjectId::from("a.txt"),
        meta: Metadata::new(),
    };
    origin.put(&mut object, &ObjectId::from("")).await.unwrap();
    origin
        .send(&object, stream_chunks(&[b"moving"]))
        .await
        .unwrap();
    let expected = sha256_hex(b"moving");
    let _ = origin.get(&ObjectId::from("a.txt")).await.unwrap();
    assert!(sidecar_for(dir.path(), "a.txt").is_file());

    let moved = origin
        .rename(&ObjectId::from("a.txt"), &ObjectId::from("sub"), "b.txt")
        .await
        .unwrap();
    assert_eq!(
        moved.get_meta().unwrap().content_hash.as_deref(),
        Some(expected.as_str())
    );
    assert!(!sidecar_for(dir.path(), "a.txt").exists());
    assert!(sidecar_for(&dir.path().join("sub"), "b.txt").is_file());
    assert_eq!(
        origin
            .get(&ObjectId::from("sub/b.txt"))
            .await
            .unwrap()
            .get_meta()
            .unwrap()
            .content_hash
            .as_deref(),
        Some(expected.as_str())
    );

    origin.delete(&ObjectId::from("sub/b.txt")).await.unwrap();
    assert!(!sidecar_for(&dir.path().join("sub"), "b.txt").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn sidecar_names_are_reserved_hidden_and_symlink_sidecars_are_not_trusted() {
    let outer = tempdir().unwrap();
    let root = outer.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("a.txt"), b"actual").unwrap();
    // A sidecar-named file is hidden from listings.
    std::fs::write(root.join(".nimbus-hash.a.txt"), b"hidden").unwrap();
    // A symlink sidecar pointing outside must never be read or followed.
    let outside = outer.path().join("outside.json");
    std::fs::write(&outside, b"{\"version\":1,\"key\":\"x\",\"hash\":\"bad\"}").unwrap();
    std::fs::write(root.join("b.txt"), b"bytes").unwrap();
    std::os::unix::fs::symlink(&outside, root.join(".nimbus-hash.b.txt")).unwrap();
    let origin = origin_at(root.clone());

    let mut names: Vec<String> = origin
        .list(&ObjectId::from(""))
        .await
        .unwrap()
        .iter()
        .map(Object::get_name)
        .collect();
    names.sort();
    assert_eq!(names, vec!["a.txt", "b.txt"]);

    // The symlink sidecar is ignored and the real content is hashed.
    let b = origin.get(&ObjectId::from("b.txt")).await.unwrap();
    assert_eq!(
        b.get_meta().unwrap().content_hash.as_deref(),
        Some(sha256_hex(b"bytes").as_str())
    );
    assert_eq!(
        std::fs::read(&outside).unwrap(),
        b"{\"version\":1,\"key\":\"x\",\"hash\":\"bad\"}"
    );

    // Sidecar-prefixed names are reserved for put/rename and direct ids.
    let mut reserved = Object::Leaf {
        name: ".nimbus-hash.x".to_string(),
        id: ObjectId::from("x"),
        meta: Metadata::new(),
    };
    assert!(matches!(
        origin.put(&mut reserved, &ObjectId::from("")).await,
        Err(VaultError::Reserved(_))
    ));
    assert!(matches!(
        origin
            .rename(
                &ObjectId::from("a.txt"),
                &ObjectId::from(""),
                ".nimbus-hash.x"
            )
            .await,
        Err(VaultError::Reserved(_))
    ));
    assert!(matches!(
        origin.get(&ObjectId::from(".nimbus-hash.a.txt")).await,
        Err(VaultError::Reserved(_))
    ));

    // An escaping file symlink has no content hash (its target is never read).
    let outside_file = outer.path().join("secret.txt");
    std::fs::write(&outside_file, b"secret").unwrap();
    std::os::unix::fs::symlink(&outside_file, root.join("secret-link")).unwrap();
    let link = origin.get(&ObjectId::from("secret-link")).await.unwrap();
    assert_eq!(link.get_meta().unwrap().content_hash, None);
}

#[tokio::test]
async fn a_foreign_sidecar_is_left_untouched_while_get_and_list_still_hash_the_file() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("notes"), b"real content").unwrap();
    let foreign = b"my own notes, not json";
    std::fs::write(sidecar_for(dir.path(), "notes"), foreign).unwrap();
    let origin = origin_at(dir.path().to_path_buf());
    let expected = sha256_hex(b"real content");

    let got = origin.get(&ObjectId::from("notes")).await.unwrap();
    assert_eq!(
        got.get_meta().unwrap().content_hash.as_deref(),
        Some(expected.as_str())
    );
    assert_eq!(
        std::fs::read(sidecar_for(dir.path(), "notes")).unwrap(),
        foreign
    );

    let first_list = origin.list(&ObjectId::from("")).await.unwrap();
    assert_eq!(
        first_list.len(),
        1,
        "the sidecar must stay hidden: {first_list:?}"
    );
    assert_eq!(
        first_list[0].get_meta().unwrap().content_hash.as_deref(),
        Some(expected.as_str())
    );
    assert_eq!(
        std::fs::read(sidecar_for(dir.path(), "notes")).unwrap(),
        foreign
    );

    let second_list = origin.list(&ObjectId::from("")).await.unwrap();
    assert_eq!(
        second_list[0].get_meta().unwrap().content_hash.as_deref(),
        Some(expected.as_str())
    );
    assert_eq!(
        std::fs::read(sidecar_for(dir.path(), "notes")).unwrap(),
        foreign
    );
}

#[tokio::test]
async fn send_with_a_foreign_sidecar_preserves_it_and_reports_the_new_hash() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("notes"), b"old").unwrap();
    let foreign = b"my own notes, not json";
    std::fs::write(sidecar_for(dir.path(), "notes"), foreign).unwrap();
    let origin = origin_at(dir.path().to_path_buf());
    let object = Object::Leaf {
        name: "notes".to_string(),
        id: ObjectId::from("notes"),
        meta: Metadata::new(),
    };
    origin
        .send(&object, stream_chunks(&[b"new ", b"content"]))
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(sidecar_for(dir.path(), "notes")).unwrap(),
        foreign
    );

    let got = origin.get(&ObjectId::from("notes")).await.unwrap();
    assert_eq!(
        got.get_meta().unwrap().content_hash.as_deref(),
        Some(sha256_hex(b"new content").as_str())
    );
    assert_eq!(
        std::fs::read(sidecar_for(dir.path(), "notes")).unwrap(),
        foreign
    );
}

#[tokio::test]
async fn renaming_with_foreign_sidecars_keeps_both_untouched_and_hashes_the_renamed_file() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("notes"), b"moved content").unwrap();
    let source_foreign = b"source user file";
    let dest_foreign = b"destination user file";
    std::fs::write(sidecar_for(dir.path(), "notes"), source_foreign).unwrap();
    std::fs::write(sidecar_for(dir.path(), "other"), dest_foreign).unwrap();
    let origin = origin_at(dir.path().to_path_buf());

    let renamed = origin
        .rename(&ObjectId::from("notes"), &ObjectId::from(""), "other")
        .await
        .unwrap();
    assert_eq!(
        renamed.get_meta().unwrap().content_hash.as_deref(),
        Some(sha256_hex(b"moved content").as_str())
    );
    assert_eq!(
        std::fs::read(sidecar_for(dir.path(), "notes")).unwrap(),
        source_foreign
    );
    assert_eq!(
        std::fs::read(sidecar_for(dir.path(), "other")).unwrap(),
        dest_foreign
    );
}

#[tokio::test]
async fn renaming_replaces_an_own_source_sidecar_but_leaves_a_foreign_destination_sidecar_alone() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("notes"), b"moved content").unwrap();
    let origin = origin_at(dir.path().to_path_buf());
    // Reading the file once creates our own sidecar for the source name.
    origin.get(&ObjectId::from("notes")).await.unwrap();
    assert!(sidecar_for(dir.path(), "notes").is_file());
    let dest_foreign = b"destination user file";
    std::fs::write(sidecar_for(dir.path(), "other"), dest_foreign).unwrap();

    let renamed = origin
        .rename(&ObjectId::from("notes"), &ObjectId::from(""), "other")
        .await
        .unwrap();
    assert!(!sidecar_for(dir.path(), "notes").exists());
    assert_eq!(
        std::fs::read(sidecar_for(dir.path(), "other")).unwrap(),
        dest_foreign
    );
    assert_eq!(
        renamed.get_meta().unwrap().content_hash.as_deref(),
        Some(sha256_hex(b"moved content").as_str())
    );
}

#[tokio::test]
async fn deleting_a_file_with_a_foreign_sidecar_leaves_the_foreign_sidecar_alone() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("notes"), b"content").unwrap();
    let foreign = b"my own notes, not json";
    std::fs::write(sidecar_for(dir.path(), "notes"), foreign).unwrap();
    let origin = origin_at(dir.path().to_path_buf());

    origin.delete(&ObjectId::from("notes")).await.unwrap();
    assert!(!dir.path().join("notes").exists());
    assert_eq!(
        std::fs::read(sidecar_for(dir.path(), "notes")).unwrap(),
        foreign
    );
}

#[tokio::test]
async fn a_sidecar_that_is_foreign_json_or_oversize_is_treated_as_foreign() {
    let dir = tempdir().unwrap();
    let extra_field = br#"{"version":1,"key":"x","hash":"y","extra":1}"#.to_vec();
    let other_shape = br#"{"a":1}"#.to_vec();
    let mut oversize = br#"{"version":1,"key":"x","hash":"y"}"#.to_vec();
    oversize.resize(8192, b' ');
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("extra", extra_field),
        ("shape", other_shape),
        ("oversize", oversize),
    ];
    for (name, foreign) in &cases {
        std::fs::write(dir.path().join(name), format!("content of {name}")).unwrap();
        std::fs::write(sidecar_for(dir.path(), name), foreign).unwrap();
    }
    let origin = origin_at(dir.path().to_path_buf());

    for (name, foreign) in &cases {
        let expected = sha256_hex(format!("content of {name}").as_bytes());
        let got = origin.get(&ObjectId::from(*name)).await.unwrap();
        assert_eq!(
            got.get_meta().unwrap().content_hash.as_deref(),
            Some(expected.as_str()),
            "{name}"
        );
        assert_eq!(
            &std::fs::read(sidecar_for(dir.path(), name)).unwrap(),
            foreign,
            "{name}"
        );
    }
}

#[tokio::test]
async fn placing_a_sidecar_moves_the_temp_file_in_but_never_replaces_an_existing_entry() {
    use super::hash_cache::place_sidecar;
    let dir = tempdir().unwrap();
    let sidecar = sidecar_for(dir.path(), "notes");

    // Nothing there: the complete temp file is moved into place in one step.
    let tmp = dir.path().join(".nimbus-tmp.first");
    std::fs::write(&tmp, b"cache json").unwrap();
    place_sidecar(&tmp, &sidecar).await.unwrap();
    assert_eq!(std::fs::read(&sidecar).unwrap(), b"cache json");
    assert!(!tmp.exists(), "a rename leaves no temp file behind");

    // Something there (here a user's file): refused with AlreadyExists, bytes kept.
    std::fs::write(&sidecar, b"user bytes").unwrap();
    let tmp = dir.path().join(".nimbus-tmp.second");
    std::fs::write(&tmp, b"cache json").unwrap();
    let error = place_sidecar(&tmp, &sidecar).await.unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&sidecar).unwrap(), b"user bytes");
}

#[test]
fn only_a_refused_rename_that_is_not_already_exists_falls_back_to_a_hard_link() {
    use super::hash_cache::needs_link_fallback;
    use std::io::{Error, ErrorKind};
    assert!(!needs_link_fallback(&Error::from(ErrorKind::AlreadyExists)));
    assert!(needs_link_fallback(&Error::from(ErrorKind::Unsupported)));
    assert!(needs_link_fallback(&Error::from(ErrorKind::InvalidInput)));
}

#[cfg(unix)]
#[tokio::test]
async fn a_fifo_at_a_sidecar_name_is_foreign_and_does_not_hang_get() {
    use std::os::unix::fs::FileTypeExt as _;
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("notes"), b"content").unwrap();
    let fifo = sidecar_for(dir.path(), "notes");
    let status = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(status.success());
    let origin = origin_at(dir.path().to_path_buf());

    let got = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        origin.get(&ObjectId::from("notes")),
    )
    .await
    .expect("a FIFO sidecar must not block get")
    .unwrap();
    assert_eq!(
        got.get_meta().unwrap().content_hash.as_deref(),
        Some(sha256_hex(b"content").as_str())
    );
    assert!(
        std::fs::symlink_metadata(&fifo)
            .unwrap()
            .file_type()
            .is_fifo()
    );
}

#[tokio::test]
async fn a_failed_send_keeps_the_old_content_and_its_valid_hash() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("file.txt"), b"original").unwrap();
    let origin = origin_at(dir.path().to_path_buf());
    let expected = sha256_hex(b"original");
    let got = origin.get(&ObjectId::from("file.txt")).await.unwrap();
    assert_eq!(
        got.get_meta().unwrap().content_hash.as_deref(),
        Some(expected.as_str())
    );
    assert!(sidecar_for(dir.path(), "file.txt").is_file());

    let payload: ByteStream = Box::pin(futures::stream::iter(vec![
        Ok(bytes::Bytes::from_static(b"partial ")),
        Err(VaultError::OriginError("boom".to_string())),
    ]));
    let object = Object::Leaf {
        name: "file.txt".to_string(),
        id: ObjectId::from("file.txt"),
        meta: Metadata::new(),
    };
    assert!(origin.send(&object, payload).await.is_err());

    assert_eq!(
        std::fs::read(dir.path().join("file.txt")).unwrap(),
        b"original"
    );
    let after = origin.get(&ObjectId::from("file.txt")).await.unwrap();
    assert_eq!(
        after.get_meta().unwrap().content_hash.as_deref(),
        Some(expected.as_str())
    );
}

#[tokio::test]
async fn fs_fs_sync_treats_same_content_with_different_mtime_as_unchanged() {
    use crate::vault::Vault;
    use std::sync::Arc;

    let src_dir = tempdir().unwrap();
    let dst_dir = tempdir().unwrap();
    let src_path = src_dir.path().join("a.txt");
    std::fs::write(&src_path, b"same").unwrap();
    let src = Vault::from_parts(
        "src".to_string(),
        Arc::new(OriginFileSystem::new(src_dir.path().to_path_buf())),
        ObjectId::from(""),
    )
    .unwrap();
    let dst_origin = OriginFileSystem::new(dst_dir.path().to_path_buf());
    let root = ObjectId::from("");

    let first = src.push(&root, &dst_origin).await.unwrap();
    assert_eq!(first.copied.len(), 1);

    // Re-touch the source without changing bytes: the content hashes still match.
    let original = std::fs::metadata(&src_path).unwrap().modified().unwrap();
    let later = original + std::time::Duration::from_secs(60);
    std::fs::OpenOptions::new()
        .write(true)
        .open(&src_path)
        .unwrap()
        .set_modified(later)
        .unwrap();
    let second = src.push(&root, &dst_origin).await.unwrap();
    assert!(second.copied.is_empty(), "{second:?}");
    assert_eq!(second.unchanged, 1);
    assert!(second.conflicts.is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn fs_fs_sync_copies_a_same_size_same_mtime_content_change() {
    use crate::vault::Vault;
    use std::sync::Arc;

    let src_dir = tempdir().unwrap();
    let dst_dir = tempdir().unwrap();
    let src_path = src_dir.path().join("a.txt");
    std::fs::write(&src_path, b"aaaa").unwrap();
    let src = Vault::from_parts(
        "src".to_string(),
        Arc::new(OriginFileSystem::new(src_dir.path().to_path_buf())),
        ObjectId::from(""),
    )
    .unwrap();
    let dst = Vault::from_parts(
        "dst".to_string(),
        Arc::new(OriginFileSystem::new(dst_dir.path().to_path_buf())),
        ObjectId::from(""),
    )
    .unwrap();
    let root = ObjectId::from("");

    src.push(&root, dst.get_origin().as_ref()).await.unwrap();
    let original = std::fs::metadata(&src_path).unwrap().modified().unwrap();
    std::fs::write(&src_path, b"bbbb").unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&src_path)
        .unwrap()
        .set_modified(original)
        .unwrap();

    let report = src.push(&root, dst.get_origin().as_ref()).await.unwrap();
    assert_eq!(report.copied, vec![ObjectId::from("a.txt")], "{report:?}");
    assert_eq!(
        std::fs::read(dst_dir.path().join("a.txt")).unwrap(),
        b"bbbb"
    );
}

#[tokio::test]
async fn publish_guard_rejects_a_replaced_destination_identity() {
    let dir = tempdir().unwrap();
    let written = dir.path().join("written.tmp");
    let replacement = dir.path().join("replacement.tmp");
    let dest = dir.path().join("a.txt");
    std::fs::write(&written, b"one").unwrap();
    std::fs::rename(&written, &dest).unwrap();
    let stamp = super::hash_cache::stamp_of(&std::fs::metadata(&dest).unwrap());
    // Another writer replaces the destination with a file of different length and deliberately
    // distinct mtime before the sidecar is published, so the test does not depend on clock-tick
    // uniqueness for the weaker Windows identity fallback.
    std::fs::write(&replacement, b"two-longer").unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&replacement)
        .unwrap()
        .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(120))
        .unwrap();
    std::fs::remove_file(&dest).unwrap();
    std::fs::rename(&replacement, &dest).unwrap();

    super::hash_cache::record_hash(&dest, Some(stamp), &sha256_hex(b"one")).await;
    assert!(!sidecar_for(dir.path(), "a.txt").exists());
    let origin = origin_at(dir.path().to_path_buf());
    let got = origin.get(&ObjectId::from("a.txt")).await.unwrap();
    assert_eq!(
        got.get_meta().unwrap().content_hash.as_deref(),
        Some(sha256_hex(b"two-longer").as_str())
    );

    // The same file identity publishes its sidecar normally.
    let matched = dir.path().join("matched.tmp");
    let matched_dest = dir.path().join("b.txt");
    std::fs::write(&matched, b"same").unwrap();
    std::fs::rename(&matched, &matched_dest).unwrap();
    let stamp = super::hash_cache::stamp_of(&std::fs::metadata(&matched_dest).unwrap());
    super::hash_cache::record_hash(&matched_dest, Some(stamp), &sha256_hex(b"same")).await;
    assert!(sidecar_for(dir.path(), "b.txt").is_file());
    let got = origin.get(&ObjectId::from("b.txt")).await.unwrap();
    assert_eq!(
        got.get_meta().unwrap().content_hash.as_deref(),
        Some(sha256_hex(b"same").as_str())
    );

    // A rename whose destination changed before publishing also skips the sidecar.
    let from = dir.path().join("from.txt");
    let to = dir.path().join("moved.txt");
    let other = dir.path().join("other.tmp");
    std::fs::write(&from, b"old").unwrap();
    std::fs::rename(&from, &to).unwrap();
    let stamp = super::hash_cache::stamp_of(&std::fs::metadata(&to).unwrap());
    std::fs::write(&other, b"new-longer").unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&other)
        .unwrap()
        .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(120))
        .unwrap();
    std::fs::remove_file(&to).unwrap();
    std::fs::rename(&other, &to).unwrap();
    super::hash_cache::finish_rename(&from, &to, Some((stamp, sha256_hex(b"old")))).await;
    assert!(!sidecar_for(dir.path(), "moved.txt").exists());
    let got = origin.get(&ObjectId::from("moved.txt")).await.unwrap();
    assert_eq!(
        got.get_meta().unwrap().content_hash.as_deref(),
        Some(sha256_hex(b"new-longer").as_str())
    );
}

#[cfg(unix)]
#[tokio::test]
async fn publish_guard_rejects_an_in_place_edit_preserving_size_and_mtime() {
    use std::os::unix::fs::MetadataExt as _;

    let dir = tempdir().unwrap();
    let dest = dir.path().join("a.txt");
    std::fs::write(&dest, b"aaaa").unwrap();
    let stamp = super::hash_cache::stamp_of(&std::fs::metadata(&dest).unwrap());
    let original = std::fs::metadata(&dest).unwrap();
    let original_mtime = original.modified().unwrap();
    let before_ctime = (original.ctime(), original.ctime_nsec());

    // Overwrite in place with the same length and restore mtime. Repeat only if the filesystem
    // clock has not advanced ctime yet, so this proves the ctime check without depending on
    // coarse timestamp ticks.
    let start = std::time::Instant::now();
    loop {
        std::fs::write(&dest, b"bbbb").unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&dest)
            .unwrap()
            .set_modified(original_mtime)
            .unwrap();
        let now = std::fs::metadata(&dest).unwrap();
        if (now.ctime(), now.ctime_nsec()) != before_ctime {
            break;
        }
        assert!(
            start.elapsed() < std::time::Duration::from_secs(2),
            "filesystem ctime did not advance"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    super::hash_cache::record_hash(&dest, Some(stamp), &sha256_hex(b"aaaa")).await;
    assert!(!sidecar_for(dir.path(), "a.txt").exists());
    let origin = origin_at(dir.path().to_path_buf());
    let got = origin.get(&ObjectId::from("a.txt")).await.unwrap();
    assert_eq!(
        got.get_meta().unwrap().content_hash.as_deref(),
        Some(sha256_hex(b"bbbb").as_str())
    );

    // A matching post-rename stamp still publishes.
    let good = dir.path().join("good.txt");
    std::fs::write(&good, b"good").unwrap();
    let stamp = super::hash_cache::stamp_of(&std::fs::metadata(&good).unwrap());
    super::hash_cache::record_hash(&good, Some(stamp), &sha256_hex(b"good")).await;
    assert!(sidecar_for(dir.path(), "good.txt").is_file());
    let got = origin.get(&ObjectId::from("good.txt")).await.unwrap();
    assert_eq!(
        got.get_meta().unwrap().content_hash.as_deref(),
        Some(sha256_hex(b"good").as_str())
    );
}

#[tokio::test]
async fn sidecar_names_are_reserved_and_hidden_case_insensitively_on_platform_paths() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), b"x").unwrap();
    std::fs::write(dir.path().join(".NIMBUS-HASH.a.txt"), b"user file").unwrap();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    let origin = origin_at(dir.path().to_path_buf());

    let mut names: Vec<String> = origin
        .list(&ObjectId::from(""))
        .await
        .unwrap()
        .iter()
        .map(Object::get_name)
        .collect();
    names.sort();
    assert_eq!(names, vec!["a.txt", "sub"]);

    let mut mixed = Object::Leaf {
        name: ".Nimbus-Hash.x".to_string(),
        id: ObjectId::from("x"),
        meta: Metadata::new(),
    };
    assert!(matches!(
        origin.put(&mut mixed, &ObjectId::from("")).await,
        Err(VaultError::Reserved(_))
    ));
    assert!(matches!(
        origin
            .rename(
                &ObjectId::from("a.txt"),
                &ObjectId::from(""),
                ".NIMBUS-HASH.x"
            )
            .await,
        Err(VaultError::Reserved(_))
    ));
    for id in [".NIMBUS-HASH.a.txt", "sub/.NIMBUS-HASH.a.txt"] {
        assert!(
            matches!(
                origin.get(&ObjectId::from(id)).await,
                Err(VaultError::Reserved(_))
            ),
            "{id:?}"
        );
    }
    #[cfg(windows)]
    {
        let id = ObjectId::from("sub\\.NIMBUS-HASH.a.txt");
        assert!(matches!(
            origin.get(&id).await,
            Err(VaultError::Reserved(_))
        ));
        assert!(matches!(
            origin.delete(&id).await,
            Err(VaultError::Reserved(_))
        ));
        let payload: ByteStream = Box::pin(futures::stream::iter(vec![Ok(
            bytes::Bytes::from_static(b"x"),
        )]));
        let object = Object::Leaf {
            name: "x".to_string(),
            id: id.clone(),
            meta: Metadata::new(),
        };
        assert!(matches!(
            origin.send(&object, payload).await,
            Err(VaultError::Reserved(_))
        ));
    }
    #[cfg(not(windows))]
    {
        // On Unix a backslash is an ordinary filename character, matching `Path::components`.
        assert!(matches!(
            origin.get(&ObjectId::from("sub\\.NIMBUS-HASH.a.txt")).await,
            Err(VaultError::NotFound(_))
        ));
    }
}
#[test]
fn windows_names_refuse_devices_streams_and_ambiguous_suffixes() {
    for name in ["CON", "con.txt", "NUL .txt", "a:b", "LPT².txt", "a.", "a "] {
        assert!(super::validate_windows_name(name).is_err(), "{name}");
    }
    for name in ["console.txt", "lpt10", "com0", "résumé.txt"] {
        assert!(super::validate_windows_name(name).is_ok(), "{name}");
    }
}

#[test]
fn windows_cache_key_changes_with_creation_time_even_at_the_same_size_and_mtime() {
    let original = super::hash_cache::windows_cache_key(4, "10:0", 100);
    let replaced = super::hash_cache::windows_cache_key(4, "10:0", 101);
    assert_ne!(original, replaced);
    assert_ne!(original, super::hash_cache::portable_cache_key(4, "10:0"));
}

#[test]
fn rename_error_classification_covers_unsupported_and_keeps_real_failures() {
    use std::io::{Error, ErrorKind};
    assert!(super::is_unsupported_rename_error(
        &Error::from(ErrorKind::CrossesDevices),
        true
    ));
    assert!(super::is_unsupported_rename_error(
        &Error::from(ErrorKind::Unsupported),
        true
    ));
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        assert!(super::is_unsupported_rename_error(
            &Error::from(ErrorKind::InvalidInput),
            false
        ));
        assert!(
            !super::is_unsupported_rename_error(&Error::from(ErrorKind::InvalidInput), true),
            "invalid path input on a normal replacing rename must not become Unsupported"
        );
        for errno in [
            rustix::io::Errno::NOSYS,
            rustix::io::Errno::OPNOTSUPP,
            rustix::io::Errno::NOTSUP,
        ] {
            assert!(super::is_unsupported_rename_error(
                &Error::from_raw_os_error(errno.raw_os_error()),
                false
            ));
        }
    }
    assert!(!super::is_unsupported_rename_error(
        &Error::from(ErrorKind::PermissionDenied),
        true
    ));
    assert!(!super::is_unsupported_rename_error(
        &Error::from(ErrorKind::AlreadyExists),
        false
    ));
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[tokio::test]
async fn only_one_concurrent_no_replace_rename_can_claim_a_destination() {
    let dir = tempfile::tempdir().unwrap();
    let origin = OriginFileSystem::new(dir.path().to_path_buf());
    let a = ObjectId::from("a");
    let b = ObjectId::from("b");
    let root = ObjectId::default();
    std::fs::write(dir.path().join("a"), "a").unwrap();
    std::fs::write(dir.path().join("b"), "b").unwrap();
    let (a, b) = tokio::join!(
        origin.rename_no_replace(&a, &root, "claimed"),
        origin.rename_no_replace(&b, &root, "claimed"),
    );
    let (winner, loser, error) = match (a, b) {
        (Ok(_), Err(error)) => ("a", "b", error),
        (Err(error), Ok(_)) => ("b", "a", error),
        results => panic!("expected one winner, got {results:?}"),
    };
    assert!(error.to_string().contains("already exists"), "{error}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("claimed")).unwrap(),
        winner
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join(loser)).unwrap(),
        loser
    );
    assert!(!dir.path().join(winner).exists());
}
