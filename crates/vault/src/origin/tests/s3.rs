use super::*;
use super::{connector::map_reqwest_error, test_env};
use crate::{
    config::OriginConfig,
    error::VaultError,
    object::{Metadata, Object, ObjectId},
    origin::{
        Origin,
        fs::OriginFileSystem,
        s3::credentials::{self, AwsCredentials, AwsEnv},
    },
    vault::Vault,
};
use bytes::Bytes;
use chrono::{DateTime, Duration, SecondsFormat, TimeZone, Utc};
use futures::stream::{self, BoxStream, StreamExt};
use http::StatusCode;
use object_store::{
    Attributes, CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta,
    ObjectStore, ObjectStoreExt, PutMode, PutMultipartOptions, PutOptions, PutPayload, PutResult,
    UploadPart, memory::InMemory, path::Path as StorePath,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt,
    path::Path as StdPath,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tempfile::tempdir;

fn at(y: i32, mo: u32, d: u32, nanosecond: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, mo, d, 12, 0, 0).unwrap() + Duration::nanoseconds(nanosecond as i64)
}

fn test_origin(prefix: Option<&str>, part_size: usize) -> OriginS3 {
    OriginS3::from_store(Arc::new(InMemory::new()), prefix, part_size).unwrap()
}

fn leaf(name: &str, meta: Metadata) -> Object {
    Object::Leaf {
        name: name.to_string(),
        id: ObjectId::from(name),
        meta,
    }
}

fn branch(name: &str, meta: Metadata) -> Object {
    Object::Branch {
        name: name.to_string(),
        id: ObjectId::from(name),
        meta,
        children: None,
    }
}

fn stream_of(chunks: Vec<Result<Bytes, VaultError>>) -> ByteStream {
    Box::pin(stream::iter(chunks))
}

fn bytes_stream(chunks: &[&'static [u8]]) -> ByteStream {
    stream_of(
        chunks
            .iter()
            .map(|chunk| Ok(Bytes::from_static(chunk)))
            .collect(),
    )
}

async fn collect(mut stream: ByteStream) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(chunk) = stream.next().await {
        out.extend_from_slice(&chunk.unwrap());
    }
    out
}

async fn names(origin: &OriginS3, id: &str) -> Vec<String> {
    let mut names: Vec<String> = origin
        .list(&ObjectId::from(id))
        .await
        .unwrap()
        .into_iter()
        .map(|object| object.get_name())
        .collect();
    names.sort();
    names
}

async fn seed_object<S: ObjectStore + ?Sized>(store: &S, key: &str, bytes: &'static [u8]) {
    store
        .put_opts(
            &StorePath::parse(key).unwrap(),
            PutPayload::from_static(bytes),
            PutOptions::default(),
        )
        .await
        .unwrap();
}

async fn stored_bytes<S: ObjectStore + ?Sized>(store: &S, key: &str) -> Option<Vec<u8>> {
    let path = StorePath::parse(key).unwrap();
    match store.get_opts(&path, GetOptions::default()).await {
        Ok(result) => Some(result.bytes().await.unwrap().to_vec()),
        Err(object_store::Error::NotFound { .. }) => None,
        Err(error) => panic!("unexpected store error for {key}: {error}"),
    }
}

fn assert_ambiguous_error(error: &VaultError, rel: &str) {
    match error {
        VaultError::OriginError(message) => {
            assert!(
                message.contains(&format!("'{rel}' is both a file and a folder")),
                "{message}"
            );
            assert!(message.contains("Remove one of them"), "{message}");
        }
        other => panic!("expected an ambiguity OriginError, got {other:?}"),
    }
}

async fn fetch_error(origin: &OriginS3, id: &str) -> VaultError {
    match origin.fetch(&ObjectId::from(id)).await {
        Ok(_) => panic!("expected fetch of {id} to fail"),
        Err(error) => error,
    }
}

/// Mirrors core's non-forced delete decision at the origin level: `get` the kind, refuse a
/// non-empty branch, otherwise call `origin.delete`. Returns whether delete ran.
async fn simulate_core_non_forced_delete(
    origin: &OriginS3,
    id: &ObjectId,
) -> Result<bool, VaultError> {
    let is_non_empty_branch = matches!(origin.get(id).await?, Object::Branch { .. })
        && !origin.list(id).await?.is_empty();
    if is_non_empty_branch {
        return Ok(false);
    }
    origin.delete(id).await?;
    Ok(true)
}

// --- put / send / get / fetch ---

#[tokio::test]
async fn put_send_get_and_fetch_round_trip_preserves_bytes_size_type_and_modified() {
    let origin = test_origin(None, 1024);
    let modified = at(2025, 3, 4, 123_456_789);
    let mut meta = Metadata::new();
    meta.set_content_type("text/plain".to_string())
        .set_modified(modified);

    let mut file = leaf("notes.txt", meta.clone());
    let stored = origin.put(&mut file, &ObjectId::from("")).await.unwrap();
    assert_eq!(stored.get_id().as_str(), "notes.txt");
    assert_eq!(stored.get_name(), "notes.txt");
    assert_eq!(stored.get_meta().unwrap().size, Some(0));

    origin
        .send(&stored, bytes_stream(&[b"hello", b" ", b"s3"]))
        .await
        .unwrap();

    let got = origin.get(&ObjectId::from("notes.txt")).await.unwrap();
    match got {
        Object::Leaf { ref meta, .. } => {
            assert_eq!(meta.size, Some(8));
            assert_eq!(meta.content_type.as_deref(), Some("text/plain"));
            assert_eq!(meta.modified, Some(modified));
            assert!(meta.extra.is_empty());
        }
        _ => panic!("expected a leaf"),
    }
    assert_eq!(
        collect(origin.fetch(&ObjectId::from("notes.txt")).await.unwrap()).await,
        b"hello s3"
    );

    assert!(matches!(
        origin.get(&ObjectId::from("missing")).await,
        Err(VaultError::NotFound(_))
    ));
    assert!(matches!(
        origin.fetch(&ObjectId::from("missing")).await,
        Err(VaultError::NotFound(_))
    ));
}

#[tokio::test]
async fn a_missing_content_type_round_trips_as_none_through_the_canonical_default() {
    let origin = test_origin(None, 1024);
    let mut file = leaf("blob.bin", Metadata::new());
    origin.put(&mut file, &ObjectId::from("")).await.unwrap();
    origin.send(&file, bytes_stream(&[b"data"])).await.unwrap();
    let got = origin.get(&ObjectId::from("blob.bin")).await.unwrap();
    let meta = got.get_meta().unwrap();
    assert_eq!(meta.content_type, None);
    assert_eq!(
        collect(origin.fetch(&ObjectId::from("blob.bin")).await.unwrap()).await,
        b"data"
    );
}

// --- virtual directories and listings ---

#[tokio::test]
async fn list_shows_directories_and_files_hides_markers_and_reports_missing_or_leaf_ids() {
    let origin = test_origin(None, 1024);
    let mut file = leaf("a.txt", Metadata::new());
    origin.put(&mut file, &ObjectId::from("")).await.unwrap();
    origin.send(&file, bytes_stream(&[b"hi"])).await.unwrap();

    let modified = at(2025, 5, 6, 7);
    let mut dir_meta = Metadata::new();
    dir_meta.set_modified(modified);
    let mut docs = branch("docs", dir_meta);
    origin.put(&mut docs, &ObjectId::from("")).await.unwrap();

    let mut nested = branch("sub", Metadata::new());
    origin
        .put(&mut nested, &ObjectId::from("docs"))
        .await
        .unwrap();
    let mut nested_file = leaf("inside.txt", Metadata::new());
    let stored_nested = origin
        .put(&mut nested_file, &ObjectId::from("docs/sub"))
        .await
        .unwrap();
    origin
        .send(&stored_nested, bytes_stream(&[b"deep"]))
        .await
        .unwrap();

    assert_eq!(names(&origin, "").await, vec!["a.txt", "docs"]);
    assert_eq!(names(&origin, "docs").await, vec!["sub"]);
    assert_eq!(names(&origin, "docs/sub").await, vec!["inside.txt"]);

    let empty = branch("empty", Metadata::new());
    let mut empty = empty;
    origin.put(&mut empty, &ObjectId::from("")).await.unwrap();
    // An empty directory still exists because of its marker, and lists as empty.
    assert_eq!(names(&origin, "empty").await, Vec::<String>::new());
    assert_eq!(names(&origin, "").await, vec!["a.txt", "docs", "empty"]);

    let listed = origin.list(&ObjectId::from("")).await.unwrap();
    let docs = listed
        .iter()
        .find(|object| object.get_name() == "docs")
        .unwrap();
    assert!(matches!(docs, Object::Branch { .. }));
    assert_eq!(docs.get_meta().unwrap().modified, Some(modified));
    // The internal marker is never reported as a child.
    assert!(
        listed
            .iter()
            .all(|object| object.get_name() != DIRECTORY_MARKER)
    );

    assert!(matches!(
        origin.list(&ObjectId::from("missing")).await,
        Err(VaultError::NotFound(_))
    ));
    assert!(matches!(
        origin.list(&ObjectId::from("a.txt")).await,
        Err(VaultError::NotFound(_))
    ));
    assert!(matches!(
        origin.get(&ObjectId::from("missing")).await,
        Err(VaultError::NotFound(_))
    ));
}

#[tokio::test]
async fn get_and_list_recognise_an_external_implicit_branch_without_a_marker() {
    let store = Arc::new(InMemory::new());
    let origin = OriginS3::from_store(store.clone(), None, 1024).unwrap();
    store
        .put(
            &StorePath::parse("external/child.txt").unwrap(),
            PutPayload::from_static(b"x"),
        )
        .await
        .unwrap();

    let external = origin.get(&ObjectId::from("external")).await.unwrap();
    assert!(matches!(external, Object::Branch { .. }));
    assert_eq!(names(&origin, "external").await, vec!["child.txt"]);
    assert_eq!(names(&origin, "").await, vec!["external"]);
}

// --- ambiguous names: an object and a branch sharing one key ---

#[tokio::test]
async fn an_ambiguous_key_without_a_marker_is_shown_as_a_branch_and_refuses_delete_and_fetch() {
    let store = Arc::new(InMemory::new());
    let origin = OriginS3::from_store(store.clone(), None, 1024).unwrap();
    seed_object(store.as_ref(), "docs", b"file").await;
    seed_object(store.as_ref(), "docs/report", b"report").await;

    let listed = origin.list(&ObjectId::from("")).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].get_name(), "docs");
    assert!(matches!(&listed[0], Object::Branch { .. }));
    assert!(matches!(
        origin.get(&ObjectId::from("docs")).await.unwrap(),
        Object::Branch { .. }
    ));
    assert_eq!(names(&origin, "docs").await, vec!["report"]);

    let delete_error = origin.delete(&ObjectId::from("docs")).await.unwrap_err();
    assert_ambiguous_error(&delete_error, "docs");
    assert_eq!(
        stored_bytes(store.as_ref(), "docs").await.as_deref(),
        Some(&b"file"[..])
    );
    assert_eq!(
        stored_bytes(store.as_ref(), "docs/report").await.as_deref(),
        Some(&b"report"[..])
    );

    let fetch_error = fetch_error(&origin, "docs").await;
    assert_ambiguous_error(&fetch_error, "docs");

    let mut bad_send = leaf("docs", Metadata::new());
    bad_send.with_id(ObjectId::from("docs"));
    let send_error = origin
        .send(&bad_send, bytes_stream(&[b"nope"]))
        .await
        .unwrap_err();
    assert_ambiguous_error(&send_error, "docs");
    assert_eq!(
        stored_bytes(store.as_ref(), "docs").await.as_deref(),
        Some(&b"file"[..])
    );

    origin.delete(&ObjectId::from("docs/report")).await.unwrap();
    assert_eq!(stored_bytes(store.as_ref(), "docs/report").await, None);
    assert_eq!(
        stored_bytes(store.as_ref(), "docs").await.as_deref(),
        Some(&b"file"[..])
    );
    assert!(matches!(
        origin.get(&ObjectId::from("docs")).await.unwrap(),
        Object::Leaf { .. }
    ));
    assert_eq!(
        collect(origin.fetch(&ObjectId::from("docs")).await.unwrap()).await,
        b"file"
    );
    origin.delete(&ObjectId::from("docs")).await.unwrap();
    assert_eq!(stored_bytes(store.as_ref(), "docs").await, None);
    assert!(names(&origin, "").await.is_empty());
}

#[tokio::test]
async fn an_ambiguous_key_with_a_marker_is_shown_as_a_branch_and_refuses_delete_and_fetch() {
    for with_report in [false, true] {
        let store = Arc::new(InMemory::new());
        let origin = OriginS3::from_store(store.clone(), None, 1024).unwrap();
        seed_object(store.as_ref(), "docs", b"file").await;
        seed_object(store.as_ref(), "docs/.nimbus-dir", b"").await;
        if with_report {
            seed_object(store.as_ref(), "docs/report", b"report").await;
        }

        let listed = origin.list(&ObjectId::from("")).await.unwrap();
        assert_eq!(listed.len(), 1, "with_report = {with_report}");
        assert_eq!(listed[0].get_name(), "docs");
        assert!(matches!(&listed[0], Object::Branch { .. }));
        assert!(matches!(
            origin.get(&ObjectId::from("docs")).await.unwrap(),
            Object::Branch { .. }
        ));
        let expected: Vec<String> = if with_report {
            vec!["report".to_string()]
        } else {
            Vec::new()
        };
        assert_eq!(names(&origin, "docs").await, expected);

        let delete_error = origin.delete(&ObjectId::from("docs")).await.unwrap_err();
        assert_ambiguous_error(&delete_error, "docs");
        assert_eq!(
            stored_bytes(store.as_ref(), "docs").await.as_deref(),
            Some(&b"file"[..])
        );
        assert_eq!(
            stored_bytes(store.as_ref(), "docs/.nimbus-dir")
                .await
                .as_deref(),
            Some(&b""[..])
        );

        let fetch_error = fetch_error(&origin, "docs").await;
        assert_ambiguous_error(&fetch_error, "docs");

        if with_report {
            origin.delete(&ObjectId::from("docs/report")).await.unwrap();
            assert_eq!(stored_bytes(store.as_ref(), "docs/report").await, None);
            assert_eq!(
                stored_bytes(store.as_ref(), "docs/.nimbus-dir")
                    .await
                    .as_deref(),
                Some(&b""[..])
            );
            assert!(matches!(
                origin.get(&ObjectId::from("docs")).await.unwrap(),
                Object::Branch { .. }
            ));
            let still_ambiguous = origin.delete(&ObjectId::from("docs")).await.unwrap_err();
            assert_ambiguous_error(&still_ambiguous, "docs");
            assert_eq!(
                stored_bytes(store.as_ref(), "docs").await.as_deref(),
                Some(&b"file"[..])
            );
            assert_eq!(
                stored_bytes(store.as_ref(), "docs/.nimbus-dir")
                    .await
                    .as_deref(),
                Some(&b""[..])
            );
        }
    }
}

#[tokio::test]
async fn nested_ambiguity_lists_one_branch_and_refuses_delete() {
    let store = Arc::new(InMemory::new());
    let origin = OriginS3::from_store(store.clone(), None, 1024).unwrap();
    seed_object(store.as_ref(), "a/docs", b"file").await;
    seed_object(store.as_ref(), "a/docs/x", b"child").await;

    let listed = origin.list(&ObjectId::from("a")).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].get_name(), "docs");
    assert_eq!(listed[0].get_id().as_str(), "a/docs");
    assert!(matches!(&listed[0], Object::Branch { .. }));

    let delete_error = origin.delete(&ObjectId::from("a/docs")).await.unwrap_err();
    assert_ambiguous_error(&delete_error, "a/docs");
    assert_eq!(
        stored_bytes(store.as_ref(), "a/docs").await.as_deref(),
        Some(&b"file"[..])
    );
    assert_eq!(
        stored_bytes(store.as_ref(), "a/docs/x").await.as_deref(),
        Some(&b"child"[..])
    );
}

#[tokio::test]
async fn simulating_core_non_forced_delete_never_removes_descendants_of_an_ambiguous_name() {
    let store = Arc::new(InMemory::new());
    let origin = OriginS3::from_store(store.clone(), None, 1024).unwrap();
    seed_object(store.as_ref(), "docs", b"file").await;
    seed_object(store.as_ref(), "docs/report", b"report").await;

    // get reports Branch and list is non-empty, so core refuses before calling delete.
    let ran = simulate_core_non_forced_delete(&origin, &ObjectId::from("docs"))
        .await
        .unwrap();
    assert!(!ran);
    assert_eq!(
        stored_bytes(store.as_ref(), "docs").await.as_deref(),
        Some(&b"file"[..])
    );
    assert_eq!(
        stored_bytes(store.as_ref(), "docs/report").await.as_deref(),
        Some(&b"report"[..])
    );

    // With only a marker the branch lists as empty, so core calls delete; the origin must still
    // refuse and leave both the file and the marker intact.
    let marker_store = Arc::new(InMemory::new());
    let marker_origin = OriginS3::from_store(marker_store.clone(), None, 1024).unwrap();
    seed_object(marker_store.as_ref(), "docs", b"file").await;
    seed_object(marker_store.as_ref(), "docs/.nimbus-dir", b"").await;
    let error = simulate_core_non_forced_delete(&marker_origin, &ObjectId::from("docs"))
        .await
        .unwrap_err();
    assert_ambiguous_error(&error, "docs");
    assert_eq!(
        stored_bytes(marker_store.as_ref(), "docs").await.as_deref(),
        Some(&b"file"[..])
    );
    assert_eq!(
        stored_bytes(marker_store.as_ref(), "docs/.nimbus-dir")
            .await
            .as_deref(),
        Some(&b""[..])
    );
}

#[tokio::test]
async fn ambiguous_names_are_scoped_to_the_configured_prefix() {
    let origin = test_origin(Some("p"), 1024);
    seed_object(origin.store.as_ref(), "p/docs", b"inside").await;
    seed_object(origin.store.as_ref(), "p/docs/report", b"child").await;
    // A same-named key outside the configured prefix is not part of this vault.
    seed_object(origin.store.as_ref(), "docs", b"outside").await;

    let listed = origin.list(&ObjectId::from("")).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].get_name(), "docs");
    assert!(matches!(&listed[0], Object::Branch { .. }));
    assert!(matches!(
        origin.get(&ObjectId::from("docs")).await.unwrap(),
        Object::Branch { .. }
    ));
    assert_eq!(names(&origin, "docs").await, vec!["report"]);

    let delete_error = origin.delete(&ObjectId::from("docs")).await.unwrap_err();
    assert_ambiguous_error(&delete_error, "docs");
    assert!(
        !delete_error.to_string().contains("p/docs"),
        "{delete_error}"
    );
    let fetch_error = fetch_error(&origin, "docs").await;
    assert_ambiguous_error(&fetch_error, "docs");

    assert_eq!(
        stored_bytes(origin.store.as_ref(), "p/docs")
            .await
            .as_deref(),
        Some(&b"inside"[..])
    );
    assert_eq!(
        stored_bytes(origin.store.as_ref(), "p/docs/report")
            .await
            .as_deref(),
        Some(&b"child"[..])
    );
    assert_eq!(
        stored_bytes(origin.store.as_ref(), "docs").await.as_deref(),
        Some(&b"outside"[..])
    );
}

#[tokio::test]
async fn put_refuses_an_ambiguous_leaf_target_and_an_ambiguous_destination() {
    for with_marker in [false, true] {
        let store = Arc::new(InMemory::new());
        let origin = OriginS3::from_store(store.clone(), None, 1024).unwrap();
        seed_object(store.as_ref(), "docs", b"file").await;
        if with_marker {
            seed_object(store.as_ref(), "docs/.nimbus-dir", b"").await;
        } else {
            seed_object(store.as_ref(), "docs/report", b"report").await;
        }

        let mut target = leaf("docs", Metadata::new());
        let target_error = origin
            .put(&mut target, &ObjectId::from(""))
            .await
            .unwrap_err();
        assert_ambiguous_error(&target_error, "docs");
        assert_eq!(
            stored_bytes(store.as_ref(), "docs").await.as_deref(),
            Some(&b"file"[..])
        );

        let mut branch_target = branch("docs", Metadata::new());
        let branch_error = origin
            .put(&mut branch_target, &ObjectId::from(""))
            .await
            .unwrap_err();
        assert_ambiguous_error(&branch_error, "docs");

        let mut child = leaf("new.txt", Metadata::new());
        let child_error = origin
            .put(&mut child, &ObjectId::from("docs"))
            .await
            .unwrap_err();
        assert_ambiguous_error(&child_error, "docs");
        assert!(
            !child_error.to_string().contains("it is a file"),
            "{child_error}"
        );
        assert_eq!(stored_bytes(store.as_ref(), "docs/new.txt").await, None);

        let mut nested = branch("sub", Metadata::new());
        let nested_error = origin
            .put(&mut nested, &ObjectId::from("docs"))
            .await
            .unwrap_err();
        assert_ambiguous_error(&nested_error, "docs");
        assert_eq!(
            stored_bytes(store.as_ref(), "docs/sub/.nimbus-dir").await,
            None
        );

        // Neither side was rewritten or removed.
        assert_eq!(
            stored_bytes(store.as_ref(), "docs").await.as_deref(),
            Some(&b"file"[..])
        );
        if with_marker {
            assert_eq!(
                stored_bytes(store.as_ref(), "docs/.nimbus-dir")
                    .await
                    .as_deref(),
                Some(&b""[..])
            );
        } else {
            assert_eq!(
                stored_bytes(store.as_ref(), "docs/report").await.as_deref(),
                Some(&b"report"[..])
            );
        }
    }
}

#[tokio::test]
async fn get_on_root_returns_a_branch_and_listing_an_empty_root_is_empty() {
    let origin = test_origin(None, 1024);
    let root = origin.get(&ObjectId::from("/")).await.unwrap();
    assert_eq!(root.get_id().as_str(), "/");
    assert!(matches!(root, Object::Branch { .. }));
    assert!(origin.list(&ObjectId::from("")).await.unwrap().is_empty());
    assert!(origin.list(&ObjectId::from("/")).await.unwrap().is_empty());
}

// --- put never overwrites; collisions are refused ---

#[tokio::test]
async fn put_preserves_existing_bytes_and_an_existing_branch_marker() {
    let origin = test_origin(None, 1024);
    let mut file = leaf("keep.txt", Metadata::new());
    origin.put(&mut file, &ObjectId::from("")).await.unwrap();
    origin
        .send(&file, bytes_stream(&[b"original"]))
        .await
        .unwrap();

    let mut again = leaf("keep.txt", Metadata::new());
    origin.put(&mut again, &ObjectId::from("")).await.unwrap();
    assert_eq!(
        collect(origin.fetch(&ObjectId::from("keep.txt")).await.unwrap()).await,
        b"original"
    );

    let first = at(2025, 1, 1, 0);
    let mut docs_meta = Metadata::new();
    docs_meta.set_modified(first);
    let mut docs = branch("docs", docs_meta);
    origin.put(&mut docs, &ObjectId::from("")).await.unwrap();
    let before = origin.get(&ObjectId::from("docs")).await.unwrap();

    let second = at(2026, 1, 1, 0);
    let mut docs_meta = Metadata::new();
    docs_meta.set_modified(second);
    let mut docs = branch("docs", docs_meta);
    origin.put(&mut docs, &ObjectId::from("")).await.unwrap();
    let after = origin.get(&ObjectId::from("docs")).await.unwrap();
    assert_eq!(before.get_meta().unwrap().modified, Some(first));
    assert_eq!(after.get_meta().unwrap().modified, Some(first));
}

#[tokio::test]
async fn put_refuses_leaf_and_branch_kind_collisions() {
    let origin = test_origin(None, 1024);
    let mut file = leaf("file", Metadata::new());
    origin.put(&mut file, &ObjectId::from("")).await.unwrap();
    let error = origin
        .put(&mut branch("file", Metadata::new()), &ObjectId::from(""))
        .await
        .unwrap_err();
    assert!(matches!(error, VaultError::OriginError(_)));

    let mut dir = branch("dir", Metadata::new());
    origin.put(&mut dir, &ObjectId::from("")).await.unwrap();
    let error = origin
        .put(&mut leaf("dir", Metadata::new()), &ObjectId::from(""))
        .await
        .unwrap_err();
    assert!(matches!(error, VaultError::OriginError(_)));

    // An implicit branch (children but no marker) is also a directory collision.
    let store = Arc::new(InMemory::new());
    let origin = OriginS3::from_store(store.clone(), None, 1024).unwrap();
    store
        .put(
            &StorePath::parse("implicit/a").unwrap(),
            PutPayload::from_static(b"x"),
        )
        .await
        .unwrap();
    let error = origin
        .put(&mut leaf("implicit", Metadata::new()), &ObjectId::from(""))
        .await
        .unwrap_err();
    assert!(matches!(error, VaultError::OriginError(_)));
}

#[tokio::test]
async fn send_overwrites_bytes_and_attributes() {
    let origin = test_origin(None, 1024);
    let first = at(2025, 2, 2, 0);
    let second = at(2025, 2, 3, 0);
    let mut meta = Metadata::new();
    meta.set_content_type("text/plain".to_string())
        .set_modified(first);
    let mut file = leaf("edit.txt", meta);
    let stored = origin.put(&mut file, &ObjectId::from("")).await.unwrap();
    origin
        .send(&stored, bytes_stream(&[b"first value"]))
        .await
        .unwrap();

    let mut new_meta = Metadata::new();
    new_meta
        .set_content_type("application/json".to_string())
        .set_modified(second);
    let mut edited = leaf("edit.txt", new_meta);
    edited.with_id(ObjectId::from("edit.txt"));
    origin.send(&edited, bytes_stream(&[b"{}"])).await.unwrap();

    let got = origin.get(&ObjectId::from("edit.txt")).await.unwrap();
    let meta = got.get_meta().unwrap();
    assert_eq!(meta.size, Some(2));
    assert_eq!(meta.content_type.as_deref(), Some("application/json"));
    assert_eq!(meta.modified, Some(second));
    assert_eq!(
        collect(origin.fetch(&ObjectId::from("edit.txt")).await.unwrap()).await,
        b"{}"
    );
}

#[tokio::test]
async fn send_rejects_the_root_and_non_leaf_objects() {
    let origin = test_origin(None, 1024);
    let mut root_send = leaf("x", Metadata::new());
    root_send.with_id(ObjectId::default());
    let error = origin
        .send(&root_send, bytes_stream(&[b"x"]))
        .await
        .unwrap_err();
    assert!(matches!(error, VaultError::OriginError(_)));

    let dir = branch("dir", Metadata::new());
    let error = origin.send(&dir, bytes_stream(&[b"x"])).await.unwrap_err();
    assert!(matches!(error, VaultError::OriginError(_)));
}

// --- streaming / multipart ---

/// Wraps `InMemory` to count multipart starts/aborts and request calls, and optionally simulate
/// an S3-compatible store whose conditional create (`If-None-Match`) is unsupported.
#[derive(Clone)]
struct SpyStore {
    inner: Arc<InMemory>,
    multipart_starts: Arc<AtomicUsize>,
    multipart_aborts: Arc<AtomicUsize>,
    unsupported_create: bool,
    inject_on_create: Arc<std::sync::Mutex<Option<(Bytes, Attributes)>>>,
    overwrite_puts: Arc<AtomicUsize>,
    list_calls: Arc<AtomicUsize>,
    list_with_delimiter_calls: Arc<AtomicUsize>,
    get_calls: Arc<AtomicUsize>,
    head_calls: Arc<AtomicUsize>,
}

impl fmt::Debug for SpyStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SpyStore")
    }
}
impl fmt::Display for SpyStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SpyStore")
    }
}
impl SpyStore {
    fn new() -> Self {
        SpyStore {
            inner: Arc::new(InMemory::new()),
            multipart_starts: Arc::new(AtomicUsize::new(0)),
            multipart_aborts: Arc::new(AtomicUsize::new(0)),
            unsupported_create: false,
            inject_on_create: Arc::new(std::sync::Mutex::new(None)),
            overwrite_puts: Arc::new(AtomicUsize::new(0)),
            list_calls: Arc::new(AtomicUsize::new(0)),
            list_with_delimiter_calls: Arc::new(AtomicUsize::new(0)),
            get_calls: Arc::new(AtomicUsize::new(0)),
            head_calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn unsupported_create() -> Self {
        SpyStore {
            unsupported_create: true,
            ..SpyStore::new()
        }
    }
}

#[derive(Debug)]
struct SpyUpload {
    inner: Box<dyn MultipartUpload>,
    aborts: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl MultipartUpload for SpyUpload {
    fn put_part(&mut self, data: PutPayload) -> UploadPart {
        self.inner.put_part(data)
    }
    async fn complete(&mut self) -> object_store::Result<PutResult> {
        self.inner.complete().await
    }
    async fn abort(&mut self) -> object_store::Result<()> {
        self.aborts.fetch_add(1, Ordering::SeqCst);
        self.inner.abort().await
    }
}

#[async_trait::async_trait]
impl ObjectStore for SpyStore {
    async fn put_opts(
        &self,
        location: &StorePath,
        payload: PutPayload,
        opts: PutOptions,
    ) -> object_store::Result<PutResult> {
        if self.unsupported_create && opts.mode == PutMode::Create {
            // Simulate another writer creating the object while this conditional create is
            // rejected as unsupported, so the fallback path must re-check before writing.
            let injected = self
                .inject_on_create
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take();
            if let Some((bytes, attributes)) = injected {
                self.inner
                    .put_opts(
                        location,
                        PutPayload::from_bytes(bytes),
                        PutOptions {
                            mode: PutMode::Overwrite,
                            attributes,
                            ..Default::default()
                        },
                    )
                    .await?;
            }
            return Err(object_store::Error::NotImplemented {
                operation: "conditional put".to_string(),
                implementer: "SpyStore".to_string(),
            });
        }
        if self.unsupported_create && opts.mode == PutMode::Overwrite {
            self.overwrite_puts.fetch_add(1, Ordering::SeqCst);
        }
        self.inner.put_opts(location, payload, opts).await
    }
    async fn put_multipart_opts(
        &self,
        location: &StorePath,
        opts: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.multipart_starts.fetch_add(1, Ordering::SeqCst);
        let inner = self.inner.put_multipart_opts(location, opts).await?;
        Ok(Box::new(SpyUpload {
            inner,
            aborts: self.multipart_aborts.clone(),
        }))
    }
    async fn get_opts(
        &self,
        location: &StorePath,
        options: GetOptions,
    ) -> object_store::Result<GetResult> {
        if options.head {
            self.head_calls.fetch_add(1, Ordering::SeqCst);
        } else {
            self.get_calls.fetch_add(1, Ordering::SeqCst);
        }
        self.inner.get_opts(location, options).await
    }
    fn delete_stream(
        &self,
        locations: BoxStream<'static, object_store::Result<StorePath>>,
    ) -> BoxStream<'static, object_store::Result<StorePath>> {
        self.inner.delete_stream(locations)
    }
    fn list(
        &self,
        prefix: Option<&StorePath>,
    ) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        self.list_calls.fetch_add(1, Ordering::SeqCst);
        self.inner.list(prefix)
    }
    async fn list_with_delimiter(
        &self,
        prefix: Option<&StorePath>,
    ) -> object_store::Result<ListResult> {
        self.list_with_delimiter_calls
            .fetch_add(1, Ordering::SeqCst);
        self.inner.list_with_delimiter(prefix).await
    }
    async fn copy_opts(
        &self,
        from: &StorePath,
        to: &StorePath,
        options: CopyOptions,
    ) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}

#[tokio::test]
async fn put_into_a_large_directory_and_fetch_of_a_plain_file_make_constant_requests() {
    // Putting a child into a directory with many entries checks the parent with one HEAD and
    // lazily probes the new target name instead of draining the directory with a delimiter list.
    let spy = Arc::new(SpyStore::new());
    for index in 0..2500 {
        seed_object(spy.inner.as_ref(), &format!("dir/entry-{index:04}"), b"x").await;
    }
    let origin = OriginS3::from_store(spy.clone(), None, 1024).unwrap();
    let mut child = leaf("new.txt", Metadata::new());
    origin
        .put(&mut child, &ObjectId::from("dir"))
        .await
        .unwrap();
    assert_eq!(spy.list_with_delimiter_calls.load(Ordering::SeqCst), 0);
    assert_eq!(spy.list_calls.load(Ordering::SeqCst), 1);
    assert_eq!(spy.head_calls.load(Ordering::SeqCst), 3);
    assert_eq!(spy.get_calls.load(Ordering::SeqCst), 0);

    // Fetch of a plain file is one GET plus one descendant probe, with no HEADs.
    let spy = Arc::new(SpyStore::new());
    seed_object(spy.inner.as_ref(), "plain.txt", b"data").await;
    let origin = OriginS3::from_store(spy.clone(), None, 1024).unwrap();
    assert_eq!(
        collect(origin.fetch(&ObjectId::from("plain.txt")).await.unwrap()).await,
        b"data"
    );
    assert_eq!(spy.get_calls.load(Ordering::SeqCst), 1);
    assert_eq!(spy.list_calls.load(Ordering::SeqCst), 1);
    assert_eq!(spy.head_calls.load(Ordering::SeqCst), 0);
    assert_eq!(spy.list_with_delimiter_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn send_streams_large_payloads_as_multipart_parts_and_small_ones_as_one_put() {
    let spy = Arc::new(SpyStore::new());
    let origin = OriginS3::from_store(spy.clone(), None, 8).unwrap();
    let modified = at(2025, 4, 4, 9);

    let mut small = leaf("small.bin", Metadata::new());
    origin.put(&mut small, &ObjectId::from("")).await.unwrap();
    origin
        .send(&small, bytes_stream(&[b"12345678"]))
        .await
        .unwrap();
    assert_eq!(spy.multipart_starts.load(Ordering::SeqCst), 0);

    let mut big_meta = Metadata::new();
    big_meta
        .set_content_type("application/octet-stream".to_string())
        .set_modified(modified);
    let mut big = leaf("big.bin", big_meta);
    origin.put(&mut big, &ObjectId::from("")).await.unwrap();
    origin
        .send(
            &big,
            stream_of(vec![
                Ok(Bytes::from_static(b"abcdefgh")),
                Ok(Bytes::from_static(b"ijkl")),
                Ok(Bytes::from_static(b"mnopqrstuvw")),
            ]),
        )
        .await
        .unwrap();
    assert_eq!(spy.multipart_starts.load(Ordering::SeqCst), 1);

    assert_eq!(
        collect(origin.fetch(&ObjectId::from("big.bin")).await.unwrap()).await,
        b"abcdefghijklmnopqrstuvw"
    );
    let got = origin.get(&ObjectId::from("big.bin")).await.unwrap();
    let meta = got.get_meta().unwrap();
    assert_eq!(meta.size, Some(23));
    // Explicitly set to the canonical default spelling: must survive round-trip as Some.
    assert_eq!(
        meta.content_type.as_deref(),
        Some("application/octet-stream")
    );
    assert_eq!(meta.modified, Some(modified));
}

#[tokio::test]
async fn a_stream_failure_mid_multipart_aborts_and_keeps_the_old_object() {
    let spy = Arc::new(SpyStore::new());
    let origin = OriginS3::from_store(spy.clone(), None, 8).unwrap();
    let mut file = leaf("file.bin", Metadata::new());
    origin.put(&mut file, &ObjectId::from("")).await.unwrap();
    origin.send(&file, bytes_stream(&[b"old"])).await.unwrap();
    assert_eq!(spy.multipart_starts.load(Ordering::SeqCst), 0);

    let failure = || {
        stream_of(vec![
            Ok(Bytes::from_static(b"12345678")),
            Ok(Bytes::from_static(b"abcd")),
            Err(VaultError::Generic("stream broke".to_string())),
        ])
    };
    let error = origin.send(&file, failure()).await.unwrap_err();
    assert!(matches!(error, VaultError::Generic(message) if message.contains("stream broke")));
    assert_eq!(spy.multipart_starts.load(Ordering::SeqCst), 1);
    assert_eq!(spy.multipart_aborts.load(Ordering::SeqCst), 1);

    assert_eq!(
        collect(origin.fetch(&ObjectId::from("file.bin")).await.unwrap()).await,
        b"old"
    );
}

// --- delete ---

#[tokio::test]
async fn delete_removes_a_leaf_or_a_whole_branch_and_leaves_siblings_alone() {
    let origin = test_origin(None, 1024);
    for name in ["keep.txt", "other.txt"] {
        let mut file = leaf(name, Metadata::new());
        origin.put(&mut file, &ObjectId::from("")).await.unwrap();
        origin.send(&file, bytes_stream(&[b"data"])).await.unwrap();
    }
    let mut docs = branch("docs", Metadata::new());
    origin.put(&mut docs, &ObjectId::from("")).await.unwrap();
    let mut sub = branch("sub", Metadata::new());
    origin.put(&mut sub, &ObjectId::from("docs")).await.unwrap();
    for (parent, name) in [("docs", "a.txt"), ("docs/sub", "b.txt")] {
        let mut file = leaf(name, Metadata::new());
        let stored = origin
            .put(&mut file, &ObjectId::from(parent))
            .await
            .unwrap();
        origin
            .send(&stored, bytes_stream(&[b"data"]))
            .await
            .unwrap();
    }

    origin.delete(&ObjectId::from("keep.txt")).await.unwrap();
    assert!(matches!(
        origin.get(&ObjectId::from("keep.txt")).await,
        Err(VaultError::NotFound(_))
    ));
    assert!(matches!(
        origin.delete(&ObjectId::from("keep.txt")).await,
        Err(VaultError::NotFound(_))
    ));

    origin.delete(&ObjectId::from("docs")).await.unwrap();
    assert!(matches!(
        origin.get(&ObjectId::from("docs")).await,
        Err(VaultError::NotFound(_))
    ));
    assert!(matches!(
        origin.list(&ObjectId::from("docs")).await,
        Err(VaultError::NotFound(_))
    ));
    assert_eq!(names(&origin, "").await, vec!["other.txt"]);

    let error = origin.delete(&ObjectId::from("/")).await.unwrap_err();
    assert!(matches!(error, VaultError::Reserved(_)));
    assert_eq!(names(&origin, "").await, vec!["other.txt"]);
}

// --- prefix scoping ---

#[tokio::test]
async fn a_prefix_scopes_every_key_and_normalizes_slashes() {
    let store = Arc::new(InMemory::new());
    let one = OriginS3::from_store(store.clone(), Some("/one/"), 1024).unwrap();
    let two = OriginS3::from_store(store.clone(), Some("two"), 1024).unwrap();

    let mut file = leaf("a.txt", Metadata::new());
    one.put(&mut file, &ObjectId::from("")).await.unwrap();
    one.send(&file, bytes_stream(&[b"one"])).await.unwrap();

    assert_eq!(names(&one, "").await, vec!["a.txt"]);
    assert!(names(&two, "").await.is_empty());
    // The raw key lives under the configured prefix and the other origin cannot see it.
    let raw = store
        .get(&StorePath::parse("one/a.txt").unwrap())
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(&raw[..], b"one");
    assert!(
        names(
            &OriginS3::from_store(store.clone(), None, 1024).unwrap(),
            ""
        )
        .await
        .len()
            == 1
    );

    for bad in ["", "/", "a//b", "../x", "a/./b"] {
        assert!(
            OriginS3::from_store(store.clone(), Some(bad), 1024).is_err(),
            "prefix {bad:?} should be refused"
        );
    }
}

// --- storage location / overlap identity ---

#[tokio::test]
async fn storage_location_reports_root_prefix_and_nested_keys_without_slashes() {
    let shared = Arc::new(InMemory::new());
    let root = OriginS3::from_store(shared.clone(), None, 1024).unwrap();
    let prefixed = OriginS3::from_store(shared.clone(), Some("/docs/"), 1024).unwrap();

    let root_location = root
        .storage_location(&ObjectId::from("/"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(root_location.key, "");
    let nested = root
        .storage_location(&ObjectId::from("docs/report"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(nested.store, root_location.store);
    assert_eq!(nested.key, "docs/report");

    let prefix_root = prefixed
        .storage_location(&ObjectId::from(""))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(prefix_root.store, root_location.store);
    assert_eq!(prefix_root.key, "docs");
    let report = prefixed
        .storage_location(&ObjectId::from("report"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(report.key, "docs/report");
    let deep = prefixed
        .storage_location(&ObjectId::from("/archive/report/"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(deep.store, root_location.store);
    assert_eq!(deep.key, "docs/archive/report");
}

#[tokio::test]
async fn storage_location_shares_identity_for_one_store_and_separates_other_stores() {
    let shared = Arc::new(InMemory::new());
    let one = OriginS3::from_store(shared.clone(), Some("docs"), 1024).unwrap();
    let two = OriginS3::from_store(shared.clone(), Some("docs/archive"), 1024).unwrap();
    let loc_one = one
        .storage_location(&ObjectId::from("report"))
        .await
        .unwrap()
        .unwrap();
    let loc_two = two
        .storage_location(&ObjectId::from("report"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(loc_one.store, loc_two.store);
    assert_eq!(loc_one.key, "docs/report");
    assert_eq!(loc_two.key, "docs/archive/report");
    let docs = StorageLocation {
        store: loc_one.store.clone(),
        key: "docs".to_string(),
    };
    assert!(docs.contains(&loc_one));
    assert!(docs.contains(&loc_two));

    let other = OriginS3::from_store(Arc::new(InMemory::new()), Some("docs"), 1024).unwrap();
    let loc_other = other
        .storage_location(&ObjectId::from("report"))
        .await
        .unwrap()
        .unwrap();
    assert_ne!(loc_one.store, loc_other.store);
    assert_eq!(loc_other.key, "docs/report");
}

#[tokio::test]
async fn storage_location_is_delegated_through_vault_and_crypt_wrappers() {
    let shared = Arc::new(InMemory::new());
    let inner = OriginS3::from_store(shared.clone(), Some("docs"), 1024).unwrap();
    let crypt_inner = OriginS3::from_store(shared, Some("docs"), 1024).unwrap();
    let id = ObjectId::from("report");
    let expected = inner.storage_location(&id).await.unwrap().unwrap();

    let vault =
        Vault::from_parts("inner".to_string(), Arc::new(inner), ObjectId::from("/")).unwrap();
    let via_vault = crate::origin::vault::OriginVault::new(Arc::new(vault));
    assert_eq!(
        via_vault.storage_location(&id).await.unwrap().unwrap(),
        expected
    );

    let crypt = crate::origin::crypt::OriginCrypt::new(
        Box::new(crypt_inner),
        crate::crypt::CryptKey::generate().unwrap(),
    );
    assert_eq!(
        crypt.storage_location(&id).await.unwrap().unwrap(),
        expected
    );
}

#[test]
fn store_identity_includes_endpoint_and_bucket_but_not_region_or_credentials() {
    let env = AwsEnv {
        access_key_id: Some("KEY".to_string()),
        secret_access_key: Some("SECRET".to_string()),
        ..Default::default()
    };
    let identity = |options: &S3Options, env: &AwsEnv| {
        build_backend_with_env(options, env, None)
            .unwrap()
            .store_identity
    };

    let base = identity(&S3Options::new("bucket"), &env);
    assert_eq!(base, "s3:aws|bucket");
    assert_eq!(
        identity(&S3Options::new("bucket").with_region("eu-west-1"), &env),
        base
    );
    let other_credentials = AwsEnv {
        access_key_id: Some("OTHER".to_string()),
        secret_access_key: Some("OTHER-SECRET".to_string()),
        session_token: Some("TOKEN".to_string()),
        ..Default::default()
    };
    assert_eq!(
        identity(&S3Options::new("bucket"), &other_credentials),
        base
    );

    let endpoint = "s3:https://minio.local:9000|bucket";
    assert_eq!(
        identity(
            &S3Options::new("bucket")
                .with_endpoint("https://minio.local:9000/")
                .with_region("eu-west-1"),
            &env
        ),
        endpoint
    );
    assert_eq!(
        identity(
            &S3Options::new("bucket").with_endpoint("https://minio.local:9000"),
            &env
        ),
        endpoint
    );
    assert_eq!(
        identity(
            &S3Options::new("other").with_endpoint("https://minio.local:9000"),
            &env
        ),
        "s3:https://minio.local:9000|other"
    );

    let env_endpoint = AwsEnv {
        endpoint_url: Some("https://minio.local:9000/".to_string()),
        ..env.clone()
    };
    assert_eq!(identity(&S3Options::new("bucket"), &env_endpoint), endpoint);

    let dir = tempdir().unwrap();
    write_files(
        dir.path(),
        "",
        "[default]\nregion = eu-west-1\nendpoint_url = https://minio.local:9000/\n",
    );
    let profile_env = AwsEnv {
        shared_credentials_file: Some(dir.path().join("credentials")),
        config_file: Some(dir.path().join("config")),
        ..Default::default()
    };
    assert_eq!(identity(&S3Options::new("bucket"), &profile_env), endpoint);
}

#[test]
fn store_identity_treats_all_aws_endpoints_as_the_default_aws_identity_and_keeps_custom_endpoints_distinct()
 {
    let env = AwsEnv {
        access_key_id: Some("KEY".to_string()),
        secret_access_key: Some("SECRET".to_string()),
        ..Default::default()
    };
    let identity = |options: &S3Options| {
        build_backend_with_env(options, &env, None)
            .unwrap()
            .store_identity
    };

    let aws = identity(&S3Options::new("bucket"));
    assert_eq!(aws, "s3:aws|bucket");
    for endpoint in [
        "https://s3.amazonaws.com",
        "https://s3.eu-west-1.amazonaws.com",
        "https://s3-eu-west-1.amazonaws.com",
        "https://s3.dualstack.eu-west-1.amazonaws.com",
        "https://s3-fips.us-gov-west-1.amazonaws.com",
        "https://bucket.s3.eu-west-1.amazonaws.com",
        "https://s3.cn-north-1.amazonaws.com.cn",
    ] {
        assert_eq!(
            identity(&S3Options::new("bucket").with_endpoint(endpoint)),
            aws,
            "endpoint {endpoint}"
        );
    }

    let minio = identity(&S3Options::new("bucket").with_endpoint("https://minio.local:9000"));
    assert_eq!(minio, "s3:https://minio.local:9000|bucket");
    assert_ne!(minio, aws);
    let minio_http = identity(&S3Options::new("bucket").with_endpoint("http://minio.local:9000"));
    assert_eq!(minio_http, "s3:http://minio.local:9000|bucket");
    assert_ne!(minio_http, minio);
}

// --- hostile ids and names; rename ---

#[tokio::test]
async fn hostile_names_and_ids_are_refused_without_touching_the_store() {
    let store = Arc::new(InMemory::new());
    let origin = OriginS3::from_store(store.clone(), Some("vault"), 1024).unwrap();

    for bad_name in ["../escape", "a/b", "..", ".", "", "nul\0name", "new\nline"] {
        let mut bad = leaf(bad_name, Metadata::new());
        let result = origin.put(&mut bad, &ObjectId::from("")).await;
        assert!(
            matches!(result, Err(VaultError::InvalidName(_))),
            "name {bad_name:?}: {result:?}"
        );
    }

    let bad_ids = [
        "../x",
        "a/../b",
        "a//b",
        ".",
        "..",
        "//abs",
        "nul\0id",
        "new\nline",
        "a/./b",
    ];
    for bad_id in bad_ids {
        let id = ObjectId::from(bad_id);
        assert!(
            matches!(origin.get(&id).await, Err(VaultError::InvalidId(_))),
            "get {bad_id:?}"
        );
        assert!(
            matches!(origin.list(&id).await, Err(VaultError::InvalidId(_))),
            "list {bad_id:?}"
        );
        assert!(
            matches!(origin.fetch(&id).await, Err(VaultError::InvalidId(_))),
            "fetch {bad_id:?}"
        );
        assert!(
            matches!(origin.delete(&id).await, Err(VaultError::InvalidId(_))),
            "delete {bad_id:?}"
        );

        let mut bad_send = leaf("valid", Metadata::new());
        bad_send.with_id(id.clone());
        assert!(
            matches!(
                origin.send(&bad_send, bytes_stream(&[b"x"])).await,
                Err(VaultError::InvalidId(_))
            ),
            "send {bad_id:?}"
        );
        let mut valid = leaf("valid", Metadata::new());
        assert!(
            matches!(
                origin.put(&mut valid, &id).await,
                Err(VaultError::InvalidId(_))
            ),
            "put into {bad_id:?}"
        );
    }

    // The directory marker name is reserved for internal markers, not user objects.
    let marker_result = origin
        .put(
            &mut leaf(DIRECTORY_MARKER, Metadata::new()),
            &ObjectId::from(""),
        )
        .await;
    assert!(
        matches!(marker_result, Err(VaultError::Reserved(_))),
        "{marker_result:?}"
    );
    assert!(
        matches!(
            origin.get(&ObjectId::from(DIRECTORY_MARKER)).await,
            Err(VaultError::InvalidId(_))
        ),
        "marker ids should not be addressable"
    );

    // Nothing was created in the bucket/prefix.
    assert!(origin.list(&ObjectId::from("")).await.unwrap().is_empty());
    let mut keys = store.list(None);
    assert!(keys.next().await.is_none());
}

#[tokio::test]
async fn rename_is_unsupported_so_callers_fall_back_to_copy_then_delete() {
    let origin = test_origin(None, 1024);
    let result = origin
        .rename(&ObjectId::from("a"), &ObjectId::from(""), "b")
        .await;
    assert!(matches!(result, Err(VaultError::Unsupported(_))));
}

// --- syncing with an fs vault ---

#[tokio::test]
async fn push_pull_between_fs_and_s3_keep_mtimes_and_a_second_sync_changes_nothing() {
    let fs_dir = tempdir().unwrap();
    std::fs::write(fs_dir.path().join("a.txt"), b"alpha").unwrap();
    std::fs::create_dir(fs_dir.path().join("docs")).unwrap();
    std::fs::write(fs_dir.path().join("docs").join("b.txt"), b"beta").unwrap();

    let local = Vault::from_parts(
        "local".to_string(),
        Arc::new(OriginFileSystem::new(fs_dir.path().to_path_buf())),
        ObjectId::default(),
    )
    .unwrap();
    let remote = Vault::from_parts(
        "remote".to_string(),
        Arc::new(test_origin(None, 64)),
        ObjectId::default(),
    )
    .unwrap();
    let root = ObjectId::default();

    let first_push = local
        .push(&root, remote.get_origin().as_ref())
        .await
        .unwrap();
    assert_eq!(first_push.copied.len(), 3);
    assert!(first_push.conflicts.is_empty());

    let source_meta = local.get_fresh("a.txt").await.unwrap().get_meta().unwrap();
    let remote_meta = remote.get_fresh("a.txt").await.unwrap().get_meta().unwrap();
    assert_eq!(source_meta.modified, remote_meta.modified);
    assert_eq!(source_meta.size, remote_meta.size);
    assert_eq!(source_meta.content_type, remote_meta.content_type);
    assert_eq!(source_meta.hash_value(), remote_meta.hash_value());

    let second_push = local
        .push(&root, remote.get_origin().as_ref())
        .await
        .unwrap();
    assert!(second_push.copied.is_empty());
    assert_eq!(second_push.unchanged, 2);
    assert!(second_push.conflicts.is_empty());

    let pull_dir = tempdir().unwrap();
    let dest = Vault::from_parts(
        "dest".to_string(),
        Arc::new(OriginFileSystem::new(pull_dir.path().to_path_buf())),
        ObjectId::default(),
    )
    .unwrap();
    let first_pull = dest
        .pull(&root, remote.get_origin().as_ref())
        .await
        .unwrap();
    assert_eq!(first_pull.copied.len(), 3);
    assert_eq!(
        std::fs::read(pull_dir.path().join("a.txt")).unwrap(),
        b"alpha"
    );
    assert_eq!(
        std::fs::read(pull_dir.path().join("docs").join("b.txt")).unwrap(),
        b"beta"
    );
    let pulled_meta = dest.get_fresh("a.txt").await.unwrap().get_meta().unwrap();
    assert_eq!(pulled_meta.modified, source_meta.modified);

    let second_pull = dest
        .pull(&root, remote.get_origin().as_ref())
        .await
        .unwrap();
    assert!(second_pull.copied.is_empty());
    assert_eq!(second_pull.unchanged, 2);
    assert!(second_pull.conflicts.is_empty());
}

// --- credentials parsing, precedence and profiles ---

#[test]
fn parse_ini_reads_sections_quotes_comments_and_crlf() {
    let ini = credentials::parse_ini(
        "# comment\r\n; another\r\n[default]\r\naws_access_key_id = AKIA\r\n\
         aws_secret_access_key=\"secret value\"\r\nregion = 'eu-west-1'\r\ntoken =   spaced  \r\n\
         \r\n[profile work]\r\nregion=us-east-1\r\n",
    );
    assert_eq!(ini["default"]["aws_access_key_id"], "AKIA");
    assert_eq!(ini["default"]["aws_secret_access_key"], "secret value");
    assert_eq!(ini["default"]["region"], "eu-west-1");
    assert_eq!(ini["default"]["token"], "spaced");
    assert_eq!(ini["profile work"]["region"], "us-east-1");
    assert!(!ini.contains_key("nope"));
}

fn env_with_files(dir: &StdPath) -> AwsEnv {
    AwsEnv {
        shared_credentials_file: Some(dir.join("credentials")),
        config_file: Some(dir.join("config")),
        ..Default::default()
    }
}

fn write_files(dir: &StdPath, credentials: &str, config: &str) {
    std::fs::write(dir.join("credentials"), credentials).unwrap();
    std::fs::write(dir.join("config"), config).unwrap();
}

#[test]
fn env_credentials_take_precedence_over_the_profile() {
    let dir = tempdir().unwrap();
    write_files(
        dir.path(),
        "[default]\naws_access_key_id = PROFILEKEY\n\
         aws_secret_access_key = PROFILESECRET\naws_session_token = PROFILETOKEN\n",
        "",
    );
    let env = AwsEnv {
        access_key_id: Some("ENVKEY".to_string()),
        secret_access_key: Some("ENVSECRET".to_string()),
        session_token: Some("ENVTOKEN".to_string()),
        ..env_with_files(dir.path())
    };

    let resolved = credentials::resolve(&env, None, Some("default")).unwrap();
    assert_eq!(
        resolved.credentials,
        Some(AwsCredentials {
            access_key_id: "ENVKEY".to_string(),
            secret_access_key: "ENVSECRET".to_string(),
            session_token: Some("ENVTOKEN".to_string()),
        })
    );
}

#[test]
fn profile_selection_and_sections_follow_the_standard_precedence() {
    let dir = tempdir().unwrap();
    write_files(
        dir.path(),
        "[default]\naws_access_key_id = DKEY\naws_secret_access_key = DSECRET\n\
         [work]\naws_access_key_id = WKEY\naws_secret_access_key = WSECRET\n\
         aws_session_token = WTOKEN\n",
        "[default]\nregion = us-west-2\n\
         [profile work]\nregion = eu-central-1\nendpoint_url = https://s3.example.com\n",
    );

    let env = env_with_files(dir.path());
    let default = credentials::resolve(&env, None, None).unwrap();
    assert_eq!(
        default
            .credentials
            .as_ref()
            .map(|c| c.access_key_id.as_str()),
        Some("DKEY")
    );
    assert_eq!(default.region.as_deref(), Some("us-west-2"));
    assert_eq!(default.endpoint, None);

    let by_config = credentials::resolve(&env, None, Some("work")).unwrap();
    assert_eq!(
        by_config.credentials,
        Some(AwsCredentials {
            access_key_id: "WKEY".to_string(),
            secret_access_key: "WSECRET".to_string(),
            session_token: Some("WTOKEN".to_string()),
        })
    );
    assert_eq!(by_config.region.as_deref(), Some("eu-central-1"));
    assert_eq!(
        by_config.endpoint.as_deref(),
        Some("https://s3.example.com")
    );

    let by_env_profile = AwsEnv {
        profile: Some("work".to_string()),
        ..env.clone()
    };
    assert_eq!(
        credentials::resolve(&by_env_profile, None, None)
            .unwrap()
            .credentials
            .map(|c| c.access_key_id),
        Some("WKEY".to_string())
    );
    let by_default_profile = AwsEnv {
        default_profile: Some("work".to_string()),
        ..env.clone()
    };
    assert_eq!(
        credentials::resolve(&by_default_profile, None, None)
            .unwrap()
            .credentials
            .map(|c| c.access_key_id),
        Some("WKEY".to_string())
    );
    // The config's `profile` wins over an environment profile selection.
    let env_other = AwsEnv {
        profile: Some("work".to_string()),
        ..env.clone()
    };
    let overridden = credentials::resolve(&env_other, None, Some("default")).unwrap();
    assert_eq!(
        overridden.credentials.map(|c| c.access_key_id),
        Some("DKEY".to_string())
    );
    assert_eq!(overridden.region.as_deref(), Some("us-west-2"));
}

#[test]
fn an_explicitly_missing_profile_is_an_error_but_a_missing_default_is_not() {
    let dir = tempdir().unwrap();
    let env = env_with_files(dir.path());

    let error = credentials::resolve(&env, None, Some("nimbus-missing-profile"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("nimbus-missing-profile"), "{error}");
    assert!(error.contains("not found"), "{error}");

    let default = credentials::resolve(&env, None, None).unwrap();
    assert_eq!(default.credentials, None);
    assert_eq!(default.region, None);
}

#[test]
fn an_unreadable_explicit_profile_file_is_an_error() {
    let dir = tempdir().unwrap();
    // A directory where the credentials file should be makes read_to_string fail with an IO
    // error other than NotFound, which must surface for an explicit profile.
    std::fs::create_dir(dir.path().join("credentials")).unwrap();
    let env = env_with_files(dir.path());
    let error = credentials::resolve(&env, None, Some("work"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("credentials"), "{error}");
    assert!(error.contains("work"), "{error}");

    // A missing default is still not an error.
    assert!(credentials::resolve(&env, None, None).is_ok());
}

#[test]
fn incomplete_profile_credentials_are_refused() {
    let dir = tempdir().unwrap();
    write_files(dir.path(), "[broken]\naws_access_key_id = only-key\n", "");
    let env = env_with_files(dir.path());
    let error = credentials::resolve(&env, None, Some("broken"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("broken"), "{error}");
    assert!(error.contains("aws_secret_access_key"), "{error}");
}

#[test]
fn debug_views_never_show_secret_values() {
    let credentials = AwsCredentials {
        access_key_id: "AKIAEXAMPLE".to_string(),
        secret_access_key: "SUPERSECRET".to_string(),
        session_token: Some("TOPSECRETTOKEN".to_string()),
    };
    let env = AwsEnv {
        access_key_id: Some("AKIAEXAMPLE".to_string()),
        secret_access_key: Some("SUPERSECRET".to_string()),
        session_token: Some("TOPSECRETTOKEN".to_string()),
        ..Default::default()
    };
    let resolved = credentials::Resolved {
        credentials: Some(credentials.clone()),
        region: None,
        endpoint: None,
    };
    for shown in [
        format!("{credentials:?}"),
        format!("{env:?}"),
        format!("{resolved:?}"),
    ] {
        assert!(!shown.contains("SUPERSECRET"), "{shown}");
        assert!(!shown.contains("TOPSECRETTOKEN"), "{shown}");
    }
}

// --- a real HTTP mock S3 server: connector, ring signing and the protocol path ---

const HTTP_TEST_BUCKET: &str = "nimbus-test-bucket";

#[derive(Clone, Debug)]
struct FakeObject {
    bytes: Vec<u8>,
    content_type: Option<String>,
    metadata: Vec<(String, String)>,
    last_modified: DateTime<Utc>,
    etag: String,
}

#[derive(Clone, Debug)]
struct RecordedRequest {
    method: String,
    path: String,
    query: String,
    authorization: Option<String>,
    content_sha256: Option<String>,
    session_token: Option<String>,
}

#[derive(Clone, Default)]
struct FakeS3 {
    objects: BTreeMap<String, FakeObject>,
    next_etag: usize,
    requests: Vec<RecordedRequest>,
}

#[derive(Clone)]
struct FakeS3State {
    inner: Arc<std::sync::Mutex<FakeS3>>,
}

impl FakeS3State {
    fn new() -> Self {
        FakeS3State {
            inner: Arc::new(std::sync::Mutex::new(FakeS3::default())),
        }
    }
    fn requests(&self) -> Vec<RecordedRequest> {
        self.inner.lock().unwrap().requests.clone()
    }
}

fn seed_fake_object(server: &FakeS3State, key: &str, bytes: &[u8]) {
    let mut state = server.inner.lock().unwrap();
    let etag = format!("\"{}\"", state.next_etag);
    state.next_etag += 1;
    state.objects.insert(
        key.to_string(),
        FakeObject {
            bytes: bytes.to_vec(),
            content_type: None,
            metadata: Vec::new(),
            last_modified: Utc::now(),
            etag,
        },
    );
}

fn fake_stored_bytes(server: &FakeS3State, key: &str) -> Option<Vec<u8>> {
    server
        .inner
        .lock()
        .unwrap()
        .objects
        .get(key)
        .map(|object| object.bytes.clone())
}

fn xml_escape(input: &str) -> String {
    let mut out = String::new();
    for c in input.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

fn response(
    status: axum::http::StatusCode,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
) -> axum::response::Response {
    let mut builder = axum::response::Response::builder().status(status);
    for (name, value) in headers {
        builder = builder.header(name, value);
    }
    builder.body(axum::body::Body::from(body)).unwrap()
}

fn object_headers(object: &FakeObject) -> Vec<(String, String)> {
    let mut headers = vec![
        ("content-length".to_string(), object.bytes.len().to_string()),
        (
            "last-modified".to_string(),
            object.last_modified.to_rfc2822(),
        ),
        ("etag".to_string(), object.etag.clone()),
    ];
    if let Some(content_type) = &object.content_type {
        headers.push(("content-type".to_string(), content_type.clone()));
    }
    headers.extend(object.metadata.iter().cloned());
    headers
}

async fn fake_s3_handler(
    axum::extract::State(state): axum::extract::State<FakeS3State>,
    method: axum::http::Method,
    uri: axum::http::Uri,
    axum::extract::Query(query): axum::extract::Query<HashMap<String, String>>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> axum::response::Response {
    let decoded = percent_encoding::percent_decode_str(uri.path())
        .decode_utf8_lossy()
        .into_owned();
    let trimmed = decoded.trim_start_matches('/');
    let (bucket, key) = match trimmed.split_once('/') {
        Some((bucket, key)) => (bucket.to_string(), key.to_string()),
        None => (trimmed.to_string(), String::new()),
    };
    let mut state = state.inner.lock().unwrap();
    let authorization = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let content_sha256 = headers
        .get("x-amz-content-sha256")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let session_token = headers
        .get("x-amz-security-token")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    state.requests.push(RecordedRequest {
        method: method.to_string(),
        path: decoded.clone(),
        query: uri.query().unwrap_or_default().to_string(),
        authorization,
        content_sha256,
        session_token,
    });

    if bucket != HTTP_TEST_BUCKET {
        return response(axum::http::StatusCode::NOT_FOUND, vec![], vec![]);
    }

    match method.as_str() {
        "PUT" if !key.is_empty() => {
            let exists = state.objects.contains_key(&key);
            if headers
                .get("if-none-match")
                .is_some_and(|value| value == "*")
                && exists
            {
                return response(StatusCode::PRECONDITION_FAILED, vec![], vec![]);
            }
            let etag = format!("\"{}\"", state.next_etag);
            state.next_etag += 1;
            let content_type = headers
                .get("content-type")
                .and_then(|value| value.to_str().ok())
                .map(str::to_string);
            let metadata: Vec<(String, String)> = headers
                .iter()
                .filter_map(|(name, value)| {
                    let name = name.as_str().to_ascii_lowercase();
                    if name.starts_with("x-amz-meta-") {
                        Some((name, value.to_str().unwrap_or_default().to_string()))
                    } else {
                        None
                    }
                })
                .collect();
            state.objects.insert(
                key,
                FakeObject {
                    bytes: body.to_vec(),
                    content_type,
                    metadata,
                    last_modified: Utc::now(),
                    etag: etag.clone(),
                },
            );
            response(StatusCode::OK, vec![("etag".to_string(), etag)], vec![])
        }
        "HEAD" if !key.is_empty() => match state.objects.get(&key) {
            Some(object) => response(StatusCode::OK, object_headers(object), vec![]),
            None => response(StatusCode::NOT_FOUND, vec![], vec![]),
        },
        "GET" if !key.is_empty() => match state.objects.get(&key) {
            Some(object) => response(StatusCode::OK, object_headers(object), object.bytes.clone()),
            None => response(StatusCode::NOT_FOUND, vec![], vec![]),
        },
        "GET" if key.is_empty() => {
            let prefix = query.get("prefix").cloned().unwrap_or_default();
            let delimiter = query.get("delimiter").cloned();
            let mut objects = Vec::new();
            let mut prefixes = BTreeSet::new();
            for (key, object) in &state.objects {
                if !key.starts_with(&prefix) {
                    continue;
                }
                let rest = &key[prefix.len()..];
                if rest.is_empty() {
                    continue;
                }
                if delimiter.as_deref() == Some("/")
                    && let Some(index) = rest.find('/')
                {
                    prefixes.insert(format!("{prefix}{}", &rest[..=index]));
                    continue;
                }
                objects.push((key, object));
            }
            let mut xml = String::from(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
                 <ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">",
            );
            xml.push_str(&format!(
                "<Name>{}</Name><Prefix>{}</Prefix><KeyCount>{}</KeyCount>\
                 <MaxKeys>1000</MaxKeys><IsTruncated>false</IsTruncated>",
                xml_escape(HTTP_TEST_BUCKET),
                xml_escape(&prefix),
                objects.len() + prefixes.len()
            ));
            for (key, object) in objects {
                xml.push_str(&format!(
                    "<Contents><Key>{}</Key><LastModified>{}</LastModified>\
                     <ETag>{}</ETag><Size>{}</Size></Contents>",
                    xml_escape(key),
                    object
                        .last_modified
                        .to_rfc3339_opts(SecondsFormat::Millis, true),
                    xml_escape(&object.etag),
                    object.bytes.len()
                ));
            }
            for prefix in prefixes {
                xml.push_str(&format!(
                    "<CommonPrefixes><Prefix>{}</Prefix></CommonPrefixes>",
                    xml_escape(&prefix)
                ));
            }
            xml.push_str("</ListBucketResult>");
            response(
                StatusCode::OK,
                vec![("content-type".to_string(), "application/xml".to_string())],
                xml.into_bytes(),
            )
        }
        "DELETE" if !key.is_empty() => {
            state.objects.remove(&key);
            response(StatusCode::NO_CONTENT, vec![], vec![])
        }
        "POST" if key.is_empty() && uri.query().is_some_and(|query| query.contains("delete")) => {
            // Minimal S3 DeleteObjects handler: enough for object_store's bulk delete path.
            let body_text = String::from_utf8_lossy(&body);
            let mut keys = Vec::new();
            let mut rest = body_text.as_ref();
            while let Some(start) = rest.find("<Key>") {
                rest = &rest[start + "<Key>".len()..];
                let Some(end) = rest.find("</Key>") else {
                    break;
                };
                keys.push(rest[..end].to_string());
                rest = &rest[end + "</Key>".len()..];
            }
            let mut xml =
                String::from("<DeleteResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">");
            for key in keys {
                state.objects.remove(&key);
                xml.push_str(&format!(
                    "<Deleted><Key>{}</Key></Deleted>",
                    xml_escape(&key)
                ));
            }
            xml.push_str("</DeleteResult>");
            response(
                StatusCode::OK,
                vec![("content-type".to_string(), "application/xml".to_string())],
                xml.into_bytes(),
            )
        }
        other => {
            eprintln!("fake S3: unhandled request {other} {decoded}");
            response(StatusCode::NOT_IMPLEMENTED, vec![], vec![])
        }
    }
}

async fn start_fake_s3() -> (String, FakeS3State) {
    let state = FakeS3State::new();
    let app = axum::Router::new()
        .fallback(fake_s3_handler)
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{address}"), state)
}

#[tokio::test]
async fn the_s3_origin_runs_put_send_get_fetch_list_and_delete_over_real_http_with_sigv4() {
    let mut env = test_env::lock_and_clear();
    env.set(&[
        ("AWS_ACCESS_KEY_ID", "AKIAIOSFODNN7EXAMPLE"),
        (
            "AWS_SECRET_ACCESS_KEY",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
        ),
    ]);
    let (endpoint, server) = start_fake_s3().await;
    let origin = OriginS3::open(
        S3Options::new(HTTP_TEST_BUCKET)
            .with_region("us-east-1")
            .with_endpoint(endpoint)
            .with_prefix("vault"),
    )
    .unwrap();

    let modified = at(2025, 6, 7, 123);
    let mut meta = Metadata::new();
    meta.set_content_type("text/plain".to_string())
        .set_modified(modified);
    let mut file = leaf("note.txt", meta);
    let stored = origin.put(&mut file, &ObjectId::from("")).await.unwrap();
    assert_eq!(stored.get_id().as_str(), "note.txt");
    origin
        .send(&stored, bytes_stream(&[b"hello", b" s3"]))
        .await
        .unwrap();

    let got = origin.get(&ObjectId::from("note.txt")).await.unwrap();
    let stored_meta = got.get_meta().unwrap();
    assert_eq!(stored_meta.size, Some(8));
    assert_eq!(stored_meta.content_type.as_deref(), Some("text/plain"));
    assert_eq!(stored_meta.modified, Some(modified));
    assert_eq!(
        stored_meta.content_hash.as_deref(),
        Some(sha256_hex(b"hello s3").as_str())
    );
    assert_eq!(
        collect(origin.fetch(&ObjectId::from("note.txt")).await.unwrap()).await,
        b"hello s3"
    );

    assert_eq!(names(&origin, "").await, vec!["note.txt"]);

    // A branch round-trips through the fake handler too (marker put + list + recursive delete).
    let mut docs = branch("docs", Metadata::new());
    origin.put(&mut docs, &ObjectId::from("")).await.unwrap();
    assert_eq!(names(&origin, "").await, vec!["docs", "note.txt"]);
    origin.delete(&ObjectId::from("docs")).await.unwrap();
    assert!(matches!(
        origin.get(&ObjectId::from("docs")).await,
        Err(VaultError::NotFound(_))
    ));

    origin.delete(&ObjectId::from("note.txt")).await.unwrap();
    assert!(matches!(
        origin.get(&ObjectId::from("note.txt")).await,
        Err(VaultError::NotFound(_))
    ));
    assert!(names(&origin, "").await.is_empty());

    let requests = server.requests();
    assert!(!requests.is_empty());
    for request in &requests {
        let authorization = request
            .authorization
            .as_deref()
            .unwrap_or_else(|| panic!("missing Authorization on {request:?}"));
        assert!(
            authorization.starts_with("AWS4-HMAC-SHA256 "),
            "unexpected Authorization: {authorization}"
        );
        assert!(
            request.content_sha256.is_some(),
            "missing x-amz-content-sha256 on {request:?}"
        );
        assert!(
            request.path.starts_with(&format!("/{HTTP_TEST_BUCKET}")),
            "path doesn't include the bucket: {request:?}"
        );
    }
    assert!(requests.iter().any(|request| {
        request.method == "PUT" && request.path == format!("/{HTTP_TEST_BUCKET}/vault/note.txt")
    }));
    assert!(requests.iter().any(|request| {
        request.method == "GET" && request.path == format!("/{HTTP_TEST_BUCKET}/vault/note.txt")
    }));
    assert!(requests.iter().any(|request| {
        request.method == "HEAD" && request.path == format!("/{HTTP_TEST_BUCKET}/vault/note.txt")
    }));
    assert!(requests.iter().any(|request| {
        request.method == "GET"
            && request.path == format!("/{HTTP_TEST_BUCKET}")
            && request.query.contains("prefix=vault")
    }));
    assert!(
        requests.iter().any(|request| {
            request.method == "DELETE"
                && request.path == format!("/{HTTP_TEST_BUCKET}/vault/note.txt")
        }) || requests.iter().any(|request| {
            request.method == "POST"
                && request.path == format!("/{HTTP_TEST_BUCKET}")
                && request.query.contains("delete")
        })
    );
    assert!(requests.iter().all(|request| {
        request
            .authorization
            .as_deref()
            .is_some_and(|value| value.contains("/us-east-1/s3/aws4_request"))
    }));
}

#[tokio::test]
async fn an_ambiguous_key_is_listed_as_one_branch_and_refuses_delete_over_real_http() {
    let mut env = test_env::lock_and_clear();
    env.set(&[
        ("AWS_ACCESS_KEY_ID", "AKIAIOSFODNN7EXAMPLE"),
        (
            "AWS_SECRET_ACCESS_KEY",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
        ),
    ]);
    let (endpoint, server) = start_fake_s3().await;
    seed_fake_object(&server, "docs", b"file");
    seed_fake_object(&server, "docs/report", b"report");
    let origin = OriginS3::open(
        S3Options::new(HTTP_TEST_BUCKET)
            .with_region("us-east-1")
            .with_endpoint(endpoint),
    )
    .unwrap();

    let listed = origin.list(&ObjectId::from("")).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].get_name(), "docs");
    assert!(matches!(&listed[0], Object::Branch { .. }));

    let delete_error = origin.delete(&ObjectId::from("docs")).await.unwrap_err();
    assert_ambiguous_error(&delete_error, "docs");
    assert_eq!(fake_stored_bytes(&server, "docs").unwrap(), b"file");
    assert_eq!(
        fake_stored_bytes(&server, "docs/report").unwrap(),
        b"report"
    );
    assert_eq!(names(&origin, "docs").await, vec!["report"]);
}

#[tokio::test]
async fn s3_error_messages_are_a_single_concise_chain_without_secrets() {
    let mut env = test_env::lock_and_clear();
    env.set(&[
        ("AWS_ACCESS_KEY_ID", "AKIAIOSFODNN7EXAMPLE"),
        (
            "AWS_SECRET_ACCESS_KEY",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
        ),
        ("AWS_SESSION_TOKEN", "SUPERSECRETSESSIONTOKEN"),
    ]);
    let origin = OriginS3::open(
        S3Options::new("bucket")
            .with_region("us-east-1")
            .with_endpoint("http://127.0.0.1:9"),
    )
    .unwrap();
    let error = origin
        .list(&ObjectId::from(""))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("S3 error:"), "{error}");
    assert_eq!(error.matches("HTTP error:").count(), 1, "{error}");
    assert_eq!(error.matches("Error performing GET").count(), 1, "{error}");
    assert_eq!(error.matches("127.0.0.1:9").count(), 1, "{error}");
    assert!(!error.contains("AKIAIOSFODNN7EXAMPLE"), "{error}");
    assert!(!error.contains("wJalrXUtnFEMI"), "{error}");
    assert!(!error.contains("SUPERSECRETSESSIONTOKEN"), "{error}");
}

#[tokio::test]
async fn the_http_connector_maps_a_refused_connection_to_a_kind_and_never_leaks_the_url() {
    let mut env = test_env::lock_and_clear();
    env.set(&[
        ("AWS_ACCESS_KEY_ID", "AKIAIOSFODNN7EXAMPLE"),
        (
            "AWS_SECRET_ACCESS_KEY",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
        ),
    ]);
    // A valid URL on a port nobody listens on: reqwest reports a connect error.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let origin = OriginS3::open(
        S3Options::new(HTTP_TEST_BUCKET)
            .with_region("us-east-1")
            .with_endpoint(format!("http://{address}")),
    )
    .unwrap();
    let error = origin.list(&ObjectId::from("")).await.unwrap_err();
    let message = error.to_string();
    assert!(!message.contains("AKIAIOSFODNN7EXAMPLE"), "{message}");
    assert!(!message.contains("wJalrXUtnFEMI"), "{message}");
}

// --- config-level option validation (open-time) ---

#[test]
fn opening_refuses_an_empty_bucket_or_prefix_and_plain_http_with_tls() {
    let _env = test_env::lock_and_clear();
    assert!(OriginS3::open(S3Options::new("")).is_err());
    assert!(OriginS3::open(S3Options::new("bucket").with_prefix("")).is_err());
    assert!(OriginS3::open(S3Options::new("bucket").with_prefix("a//b")).is_err());
    assert!(OriginS3::open(S3Options::new("bucket").with_prefix("..")).is_err());
    let tls_result = OriginS3::open(
        S3Options::new("bucket")
            .with_endpoint("http://localhost:9000")
            .with_tls(HttpTls {
                ca_file: None,
                pin_sha256: Some("ab".repeat(32)),
            }),
    );
    assert!(tls_result.is_err());
}

#[test]
fn config_relative_to_resolves_the_s3_tls_ca_file() {
    let config = OriginConfig::S3 {
        bucket: "bucket".to_string(),
        region: None,
        endpoint: Some("https://s3.example.com".to_string()),
        prefix: Some("data".to_string()),
        profile: None,
        tls: Some(HttpTls {
            ca_file: Some("ca.pem".into()),
            pin_sha256: None,
        }),
    };
    match config.relative_to(StdPath::new("/etc/nimbus")).unwrap() {
        OriginConfig::S3 { tls, prefix, .. } => {
            assert_eq!(prefix.as_deref(), Some("data"));
            assert_eq!(
                tls.unwrap().ca_file,
                Some(std::path::PathBuf::from("/etc/nimbus/ca.pem"))
            );
        }
        _ => panic!("expected an s3 config"),
    }
}

// --- review regressions: validation, environment sanitation, collisions, content types ---

fn set_profile_env_paths(env: &mut test_env::Guard, dir: &StdPath) {
    let credentials = dir.join("credentials");
    let config = dir.join("config");
    env.set(&[
        ("AWS_SHARED_CREDENTIALS_FILE", credentials.to_str().unwrap()),
        ("AWS_CONFIG_FILE", config.to_str().unwrap()),
    ]);
}

#[test]
fn open_rejects_malformed_endpoints_buckets_regions_and_profiles() {
    let _env = test_env::lock_and_clear();
    for endpoint in [
        "http://",
        "https://",
        "http://[bad",
        "http://exa mple.com",
        " http://example.com",
        "http://example.com\n",
        "http://user:pass@example.com",
        "http://example.com?list-type=2",
        "http://example.com#frag",
        "ftp://example.com",
        "http://example.com:bad",
    ] {
        assert!(
            OriginS3::open(S3Options::new("bucket").with_endpoint(endpoint)).is_err(),
            "endpoint {endpoint:?} should be refused at open"
        );
    }
    for bucket in [
        "",
        "bad bucket",
        "bad/bucket",
        "bad\\bucket",
        "bad?bucket",
        "bad#bucket",
        "bad%bucket",
        ".bad",
        "bad-",
        &"a".repeat(64),
    ] {
        assert!(
            OriginS3::open(S3Options::new(bucket)).is_err(),
            "bucket {bucket:?} should be refused at open"
        );
    }
    for region in [
        "",
        " ",
        "...",
        ".",
        "-",
        "--",
        "bad region",
        "bad/region",
        "bad:region",
        "bad?region",
        "bad#region",
    ] {
        assert!(
            OriginS3::open(S3Options::new("bucket").with_region(region)).is_err(),
            "region {region:?} should be refused at open"
        );
    }
    for profile in ["", " ", " work", "work ", "bad\nprofile", "bad[profile"] {
        assert!(
            OriginS3::open(S3Options::new("bucket").with_profile(profile)).is_err(),
            "profile {profile:?} should be refused at open"
        );
    }
}

#[test]
fn with_builders_revalidate_malformed_values() {
    let _env = test_env::lock_and_clear();
    assert!(
        OriginS3::open(S3Options::new("bucket"))
            .unwrap()
            .with_endpoint("http://")
            .is_err()
    );
    assert!(
        OriginS3::open(S3Options::new("bucket"))
            .unwrap()
            .with_region("bad region")
            .is_err()
    );
    assert!(
        OriginS3::open(S3Options::new("bucket"))
            .unwrap()
            .with_profile("bad\nprofile")
            .is_err()
    );
}

#[tokio::test]
async fn empty_env_values_are_ignored_and_region_and_endpoint_fall_back_to_profile_or_default() {
    let mut env = test_env::lock_and_clear();
    let dir = tempdir().unwrap();
    write_files(
        dir.path(),
        "[default]\naws_access_key_id = PROFILEKEY\naws_secret_access_key = PROFILESECRET\n",
        "",
    );
    set_profile_env_paths(&mut env, dir.path());
    env.set(&[
        ("AWS_ACCESS_KEY_ID", ""),
        ("AWS_SECRET_ACCESS_KEY", ""),
        ("AWS_SESSION_TOKEN", ""),
        ("AWS_REGION", ""),
        ("AWS_DEFAULT_REGION", ""),
        ("AWS_ENDPOINT_URL_S3", ""),
        ("AWS_ENDPOINT_URL", ""),
        ("AWS_ENDPOINT", ""),
        ("AWS_PROFILE", ""),
        ("AWS_DEFAULT_PROFILE", ""),
        ("AWS_ALLOW_HTTP", ""),
    ]);
    let snapshot = AwsEnv::from_process();
    assert_eq!(snapshot.access_key_id, None);
    assert_eq!(snapshot.secret_access_key, None);
    assert_eq!(snapshot.session_token, None);
    assert_eq!(snapshot.region, None);
    assert_eq!(snapshot.endpoint_url_s3, None);
    assert_eq!(snapshot.allow_http, None);

    let (endpoint, server) = start_fake_s3().await;
    let config_path = dir.path().join("config");
    std::fs::write(
        &config_path,
        format!("[default]\nregion = eu-west-1\nendpoint_url = {endpoint}\n"),
    )
    .unwrap();
    let origin = OriginS3::open(S3Options::new(HTTP_TEST_BUCKET)).unwrap();
    origin.list(&ObjectId::from("")).await.unwrap();
    let request = server.requests().pop().unwrap();
    let authorization = request.authorization.as_deref().unwrap();
    assert!(
        authorization.contains("Credential=PROFILEKEY/"),
        "{authorization}"
    );
    assert!(
        authorization.contains("/eu-west-1/s3/aws4_request"),
        "{authorization}"
    );
    assert_eq!(request.session_token, None);

    // Without a profile region/endpoint, the defaults are us-east-1 and the explicit option.
    std::fs::write(&config_path, "").unwrap();
    let (endpoint, server) = start_fake_s3().await;
    let origin = OriginS3::open(
        S3Options::new(HTTP_TEST_BUCKET)
            .with_endpoint(endpoint)
            .with_region("us-east-1"),
    )
    .unwrap();
    origin.list(&ObjectId::from("")).await.unwrap();
    let request = server.requests().pop().unwrap();
    assert!(
        request
            .authorization
            .as_deref()
            .is_some_and(|value| value.contains("/us-east-1/s3/aws4_request")),
        "{request:?}"
    );
}

#[tokio::test]
async fn empty_env_region_falls_back_to_us_east_1_without_a_profile_region() {
    let mut env = test_env::lock_and_clear();
    let dir = tempdir().unwrap();
    write_files(
        dir.path(),
        "[default]\naws_access_key_id = PROFILEKEY\naws_secret_access_key = PROFILESECRET\n",
        "",
    );
    set_profile_env_paths(&mut env, dir.path());
    env.set(&[("AWS_REGION", ""), ("AWS_DEFAULT_REGION", "")]);
    let (endpoint, server) = start_fake_s3().await;
    let origin = OriginS3::open(S3Options::new(HTTP_TEST_BUCKET).with_endpoint(endpoint)).unwrap();
    origin.list(&ObjectId::from("")).await.unwrap();
    let request = server.requests().pop().unwrap();
    assert!(
        request
            .authorization
            .as_deref()
            .is_some_and(|value| value.contains("/us-east-1/s3/aws4_request")),
        "{request:?}"
    );
}

#[test]
fn empty_endpoint_env_and_static_credentials_do_not_panic_at_open() {
    let mut env = test_env::lock_and_clear();
    env.set(&[
        ("AWS_ACCESS_KEY_ID", "KEY"),
        ("AWS_SECRET_ACCESS_KEY", "SECRET"),
        ("AWS_SESSION_TOKEN", ""),
        ("AWS_ENDPOINT_URL_S3", ""),
        ("AWS_ENDPOINT_URL", ""),
        ("AWS_ENDPOINT", ""),
        ("AWS_REGION", ""),
        ("AWS_DEFAULT_REGION", ""),
        ("AWS_ALLOW_HTTP", ""),
    ]);
    let snapshot = AwsEnv::from_process();
    assert_eq!(snapshot.endpoint_url_s3, None);
    assert_eq!(snapshot.endpoint, None);
    assert_eq!(snapshot.session_token, None);
    assert!(OriginS3::open(S3Options::new("bucket")).is_ok());
}

#[tokio::test]
async fn stale_env_session_token_is_not_attached_to_profile_credentials() {
    let mut env = test_env::lock_and_clear();
    let dir = tempdir().unwrap();
    write_files(
        dir.path(),
        "[work]\naws_access_key_id = PROFILEKEY\naws_secret_access_key = PROFILESECRET\n",
        "",
    );
    set_profile_env_paths(&mut env, dir.path());
    env.set(&[("AWS_SESSION_TOKEN", "STALE_TOKEN")]);
    let (endpoint, server) = start_fake_s3().await;
    let origin = OriginS3::open(
        S3Options::new(HTTP_TEST_BUCKET)
            .with_region("us-east-1")
            .with_endpoint(endpoint)
            .with_profile("work"),
    )
    .unwrap();
    origin.list(&ObjectId::from("")).await.unwrap();
    let request = server.requests().pop().unwrap();
    let authorization = request.authorization.as_deref().unwrap();
    assert!(
        authorization.contains("Credential=PROFILEKEY/"),
        "{authorization}"
    );
    assert_eq!(request.session_token, None, "{request:?}");
}

#[tokio::test]
async fn profile_session_token_is_used_when_profile_credentials_are_selected() {
    let mut env = test_env::lock_and_clear();
    let dir = tempdir().unwrap();
    write_files(
        dir.path(),
        "[work]\naws_access_key_id = PROFILEKEY\naws_secret_access_key = PROFILESECRET\n\
         aws_session_token = PROFILETOKEN\n",
        "",
    );
    set_profile_env_paths(&mut env, dir.path());
    let (endpoint, server) = start_fake_s3().await;
    let origin = OriginS3::open(
        S3Options::new(HTTP_TEST_BUCKET)
            .with_region("us-east-1")
            .with_endpoint(endpoint)
            .with_profile("work"),
    )
    .unwrap();
    origin.list(&ObjectId::from("")).await.unwrap();
    let request = server.requests().pop().unwrap();
    assert!(
        request
            .authorization
            .unwrap()
            .contains("Credential=PROFILEKEY/")
    );
    assert_eq!(request.session_token.as_deref(), Some("PROFILETOKEN"));
}

#[tokio::test]
async fn env_credentials_override_profile_credentials_and_tokens() {
    let mut env = test_env::lock_and_clear();
    let dir = tempdir().unwrap();
    write_files(
        dir.path(),
        "[work]\naws_access_key_id = PROFILEKEY\naws_secret_access_key = PROFILESECRET\n\
         aws_session_token = PROFILETOKEN\n",
        "",
    );
    set_profile_env_paths(&mut env, dir.path());
    env.set(&[
        ("AWS_ACCESS_KEY_ID", "ENVKEY"),
        ("AWS_SECRET_ACCESS_KEY", "ENVSECRET"),
        ("AWS_SESSION_TOKEN", "ENVTOKEN"),
    ]);
    let (endpoint, server) = start_fake_s3().await;
    let origin = OriginS3::open(
        S3Options::new(HTTP_TEST_BUCKET)
            .with_region("us-east-1")
            .with_endpoint(endpoint)
            .with_profile("work"),
    )
    .unwrap();
    origin.list(&ObjectId::from("")).await.unwrap();
    let request = server.requests().pop().unwrap();
    let authorization = request.authorization.as_deref().unwrap();
    assert!(
        authorization.contains("Credential=ENVKEY/"),
        "{authorization}"
    );
    assert!(!authorization.contains("PROFILEKEY"), "{authorization}");
    assert_eq!(request.session_token.as_deref(), Some("ENVTOKEN"));
}

#[tokio::test]
async fn aws_allow_http_accepts_aws_boolean_spellings_and_rejects_garbage() {
    let mut env = test_env::lock_and_clear();
    env.set(&[
        ("AWS_ACCESS_KEY_ID", "KEY"),
        ("AWS_SECRET_ACCESS_KEY", "SECRET"),
        ("AWS_ALLOW_HTTP", "maybe"),
    ]);
    assert!(OriginS3::open(S3Options::new("bucket").with_endpoint("http://127.0.0.1:9")).is_err());

    env.set(&[("AWS_ALLOW_HTTP", "yes")]);
    let (endpoint, _server) = start_fake_s3().await;
    let origin = OriginS3::open(
        S3Options::new(HTTP_TEST_BUCKET)
            .with_region("us-east-1")
            .with_endpoint(endpoint),
    )
    .unwrap();
    origin.list(&ObjectId::from("")).await.unwrap();
}

#[test]
fn malformed_env_endpoint_and_region_fail_at_open_not_panic() {
    let mut env = test_env::lock_and_clear();
    env.set(&[
        ("AWS_ACCESS_KEY_ID", "KEY"),
        ("AWS_SECRET_ACCESS_KEY", "SECRET"),
        ("AWS_ENDPOINT_URL_S3", "http://"),
    ]);
    let error = OriginS3::open(S3Options::new("bucket"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("s3:"), "{error}");
    assert!(error.contains("AWS_ENDPOINT_URL_S3"), "{error}");

    env.set(&[
        ("AWS_ENDPOINT_URL_S3", ""),
        ("AWS_ENDPOINT_URL", "https://[bad"),
    ]);
    let error = OriginS3::open(S3Options::new("bucket"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("AWS_ENDPOINT_URL"), "{error}");

    env.set(&[("AWS_ENDPOINT_URL", ""), ("AWS_REGION", "bad region")]);
    let error = OriginS3::open(S3Options::new("bucket"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("AWS_REGION"), "{error}");
}

#[test]
fn malformed_credentials_fail_at_open() {
    let mut env = test_env::lock_and_clear();
    env.set(&[
        ("AWS_ACCESS_KEY_ID", "bad key"),
        ("AWS_SECRET_ACCESS_KEY", "SECRET"),
    ]);
    let error = OriginS3::open(S3Options::new("bucket").with_endpoint("https://s3.example.com"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("AWS_ACCESS_KEY_ID"), "{error}");

    env.set(&[
        ("AWS_ACCESS_KEY_ID", "KEY"),
        ("AWS_SECRET_ACCESS_KEY", "bad\nsecret"),
    ]);
    let error = OriginS3::open(S3Options::new("bucket").with_endpoint("https://s3.example.com"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("AWS_SECRET_ACCESS_KEY"), "{error}");

    let dir = tempdir().unwrap();
    write_files(
        dir.path(),
        "[broken]\naws_access_key_id = bad key\naws_secret_access_key = SECRET\n",
        "",
    );
    set_profile_env_paths(&mut env, dir.path());
    let error = OriginS3::open(
        S3Options::new("bucket")
            .with_endpoint("https://s3.example.com")
            .with_profile("broken"),
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("broken"), "{error}");
    assert!(error.contains("aws_access_key_id"), "{error}");
}

#[test]
fn malformed_profile_region_and_endpoint_fail_at_open() {
    let mut env = test_env::lock_and_clear();
    let dir = tempdir().unwrap();
    write_files(
        dir.path(),
        "[default]\naws_access_key_id = K\naws_secret_access_key = S\n",
        "[default]\nregion = bad region\n",
    );
    set_profile_env_paths(&mut env, dir.path());
    let error = OriginS3::open(S3Options::new("bucket").with_endpoint("https://s3.example.com"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("profile region"), "{error}");

    std::fs::write(
        dir.path().join("config"),
        "[default]\nendpoint_url = http://user:pass@example.com\n",
    )
    .unwrap();
    let error = OriginS3::open(S3Options::new("bucket"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("profile endpoint"), "{error}");
}

#[tokio::test]
async fn send_refuses_a_leaf_id_that_names_a_branch_or_implicit_prefix() {
    let store = Arc::new(InMemory::new());
    let origin = OriginS3::from_store(store.clone(), None, 1024).unwrap();
    let mut docs = branch("docs", Metadata::new());
    origin.put(&mut docs, &ObjectId::from("")).await.unwrap();
    let mut bad = leaf("docs", Metadata::new());
    bad.with_id(ObjectId::from("docs"));
    let error = origin
        .send(&bad, bytes_stream(&[b"nope"]))
        .await
        .unwrap_err();
    assert!(matches!(error, VaultError::OriginError(_)), "{error:?}");
    assert!(matches!(
        origin.get(&ObjectId::from("docs")).await.unwrap(),
        Object::Branch { .. }
    ));

    store
        .put(
            &StorePath::parse("implicit/child").unwrap(),
            PutPayload::from_static(b"x"),
        )
        .await
        .unwrap();
    let mut bad = leaf("implicit", Metadata::new());
    bad.with_id(ObjectId::from("implicit"));
    let error = origin
        .send(&bad, bytes_stream(&[b"nope"]))
        .await
        .unwrap_err();
    assert!(matches!(error, VaultError::OriginError(_)), "{error:?}");
    assert!(matches!(
        origin.get(&ObjectId::from("implicit")).await.unwrap(),
        Object::Branch { .. }
    ));
}

#[tokio::test]
async fn put_refuses_a_destination_that_is_a_leaf() {
    let origin = test_origin(None, 1024);
    let mut file = leaf("a.txt", Metadata::new());
    origin.put(&mut file, &ObjectId::from("")).await.unwrap();
    origin
        .send(&file, bytes_stream(&[b"content"]))
        .await
        .unwrap();

    let mut child = leaf("b.txt", Metadata::new());
    let error = origin
        .put(&mut child, &ObjectId::from("a.txt"))
        .await
        .unwrap_err();
    assert!(matches!(error, VaultError::OriginError(_)), "{error:?}");
    let mut dir = branch("sub", Metadata::new());
    let error = origin
        .put(&mut dir, &ObjectId::from("a.txt"))
        .await
        .unwrap_err();
    assert!(matches!(error, VaultError::OriginError(_)), "{error:?}");

    // The file's contents and its leaf status are unchanged, and no child key was written.
    assert_eq!(
        collect(origin.fetch(&ObjectId::from("a.txt")).await.unwrap()).await,
        b"content"
    );
    assert!(matches!(
        origin.get(&ObjectId::from("a.txt")).await.unwrap(),
        Object::Leaf { .. }
    ));
    assert!(matches!(
        origin.get(&ObjectId::from("a.txt/b.txt")).await,
        Err(VaultError::NotFound(_))
    ));
}

#[tokio::test]
async fn conditional_create_fallback_rechecks_so_a_new_object_is_not_overwritten() {
    let spy = Arc::new(SpyStore::unsupported_create());
    *spy.inject_on_create.lock().unwrap() = Some((
        Bytes::from_static(b"keep"),
        attributes_for(
            Some(&{
                let mut meta = Metadata::new();
                meta.set_modified(at(2025, 1, 1, 0));
                meta
            }),
            None,
        ),
    ));
    let origin = OriginS3::from_store(spy.clone(), None, 1024).unwrap();
    let mut docs = branch("docs", Metadata::new());
    let stored = origin.put(&mut docs, &ObjectId::from("")).await.unwrap();
    assert!(matches!(stored, Object::Branch { .. }));
    assert_eq!(spy.overwrite_puts.load(Ordering::SeqCst), 0);
    let marker = StorePath::parse("docs/.nimbus-dir").unwrap();
    let bytes = spy.inner.get(&marker).await.unwrap().bytes().await.unwrap();
    assert_eq!(&bytes[..], b"keep");

    // And without an intervening writer the fallback still creates the marker.
    let spy = Arc::new(SpyStore::unsupported_create());
    let origin = OriginS3::from_store(spy.clone(), None, 1024).unwrap();
    origin
        .put(&mut branch("empty", Metadata::new()), &ObjectId::from(""))
        .await
        .unwrap();
    assert_eq!(spy.overwrite_puts.load(Ordering::SeqCst), 1);
    assert!(matches!(
        origin.get(&ObjectId::from("empty")).await.unwrap(),
        Object::Branch { .. }
    ));
}

#[tokio::test]
async fn content_type_none_text_plain_and_explicit_default_round_trip() {
    let origin = test_origin(None, 1024);
    for (name, content_type) in [
        ("none.bin", None),
        ("plain.txt", Some("text/plain")),
        ("default.bin", Some("application/octet-stream")),
        ("binary.bin", Some("binary/octet-stream")),
    ] {
        let mut meta = Metadata::new();
        if let Some(content_type) = content_type {
            meta.set_content_type(content_type.to_string());
        }
        let mut file = leaf(name, meta);
        let stored = origin.put(&mut file, &ObjectId::from("")).await.unwrap();
        origin.send(&stored, bytes_stream(&[b"x"])).await.unwrap();
        let got = origin.get(&ObjectId::from(name)).await.unwrap();
        assert_eq!(
            got.get_meta().unwrap().content_type.as_deref(),
            content_type,
            "{name}"
        );
        let listed = origin.list(&ObjectId::from("")).await.unwrap();
        let listed = listed
            .iter()
            .find(|object| object.get_name() == name)
            .unwrap();
        assert_eq!(
            listed.get_meta().unwrap().content_type.as_deref(),
            content_type,
            "list {name}"
        );
    }
}

#[tokio::test]
async fn zero_length_send_writes_a_zero_byte_object_with_attributes() {
    let origin = test_origin(None, 1024);
    let modified = at(2025, 7, 8, 9);
    let mut meta = Metadata::new();
    meta.set_content_type("text/plain".to_string())
        .set_modified(modified);
    let mut file = leaf("empty.txt", meta);
    origin.put(&mut file, &ObjectId::from("")).await.unwrap();
    origin.send(&file, stream_of(Vec::new())).await.unwrap();
    let got = origin.get(&ObjectId::from("empty.txt")).await.unwrap();
    let meta = got.get_meta().unwrap();
    assert_eq!(meta.size, Some(0));
    assert_eq!(meta.content_type.as_deref(), Some("text/plain"));
    assert_eq!(meta.modified, Some(modified));
    assert!(
        collect(origin.fetch(&ObjectId::from("empty.txt")).await.unwrap())
            .await
            .is_empty()
    );

    // An empty stream also replaces existing contents.
    let mut content = leaf("empty.txt", Metadata::new());
    content.with_id(ObjectId::from("empty.txt"));
    origin
        .send(&content, bytes_stream(&[b"old"]))
        .await
        .unwrap();
    origin.send(&content, stream_of(Vec::new())).await.unwrap();
    let got = origin.get(&ObjectId::from("empty.txt")).await.unwrap();
    assert_eq!(got.get_meta().unwrap().size, Some(0));
}

#[tokio::test]
async fn objects_without_nimbus_metadata_fall_back_to_server_last_modified_in_get_and_list() {
    let store = Arc::new(InMemory::new());
    let origin = OriginS3::from_store(store.clone(), Some("vault"), 1024).unwrap();
    let key = StorePath::parse("vault/external.txt").unwrap();
    store
        .put(&key, PutPayload::from_static(b"external"))
        .await
        .unwrap();
    let server_meta = store.get(&key).await.unwrap().meta;

    let got = origin.get(&ObjectId::from("external.txt")).await.unwrap();
    let got_meta = got.get_meta().unwrap();
    assert_eq!(got_meta.modified, Some(server_meta.last_modified));
    assert_eq!(got_meta.content_type, None);

    let listed = origin.list(&ObjectId::from("")).await.unwrap();
    let leaf = listed
        .iter()
        .find(|object| object.get_name() == "external.txt")
        .unwrap();
    let listed_meta = leaf.get_meta().unwrap();
    assert_eq!(listed_meta.modified, Some(server_meta.last_modified));
    assert_eq!(listed_meta.content_type, None);
}

#[tokio::test]
async fn delete_on_a_marker_only_branch_removes_the_marker() {
    let store = Arc::new(InMemory::new());
    let origin = OriginS3::from_store(store.clone(), None, 1024).unwrap();
    let mut empty = branch("empty", Metadata::new());
    origin.put(&mut empty, &ObjectId::from("")).await.unwrap();
    let marker = StorePath::parse("empty/.nimbus-dir").unwrap();
    assert!(store.get(&marker).await.is_ok());
    origin.delete(&ObjectId::from("empty")).await.unwrap();
    assert!(matches!(
        origin.get(&ObjectId::from("empty")).await,
        Err(VaultError::NotFound(_))
    ));
    assert!(matches!(
        origin.list(&ObjectId::from("empty")).await,
        Err(VaultError::NotFound(_))
    ));
    let mut remaining = store.list(None);
    assert!(remaining.next().await.is_none());
}

#[tokio::test]
async fn not_found_errors_report_caller_ids_not_prefixed_keys() {
    let origin = test_origin(Some("vault/prefix"), 1024);
    let missing = ObjectId::from("dir/missing.txt");
    let fetch_error = match origin.fetch(&missing).await {
        Ok(_) => panic!("expected fetch to report NotFound"),
        Err(error) => error,
    };
    for error in [
        origin.get(&missing).await.unwrap_err(),
        origin.list(&missing).await.unwrap_err(),
        fetch_error,
        origin.delete(&missing).await.unwrap_err(),
    ] {
        match error {
            VaultError::NotFound(reported) => {
                assert_eq!(reported, "dir/missing.txt");
                assert!(!reported.contains("vault/prefix"), "{reported}");
            }
            other => panic!("expected NotFound, got {other:?}"),
        }
    }
}

#[tokio::test]
// `set_linger(Some(0))` is the reliable way to make the peer send a TCP RST instead of FIN; the
// deprecation only concerns blocking on drop, which the test intends.
#[allow(deprecated)]
async fn dropped_connections_map_to_retryable_http_error_kinds() {
    use object_store::client::HttpErrorKind;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // Refused connect.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let error = reqwest::Client::new()
        .get(format!("http://{address}/"))
        .send()
        .await
        .unwrap_err();
    let mapped = map_reqwest_error(error);
    assert_eq!(mapped.kind(), HttpErrorKind::Connect);

    // Timeout.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let stalled = tokio::spawn(async move {
        let (_socket, _) = listener.accept().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    });
    let error = reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(100))
        .build()
        .unwrap()
        .get(format!("http://{address}/"))
        .send()
        .await
        .unwrap_err();
    let mapped = map_reqwest_error(error);
    assert_eq!(mapped.kind(), HttpErrorKind::Timeout);
    stalled.abort();

    // Server closes after partial headers: hyper reports an incomplete message, which must map
    // to Request (not Unknown) so object_store retries an idempotent GET.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let partial = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buffer = [0u8; 1024];
        let _ = socket.read(&mut buffer).await;
        let _ = socket
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 10\r\n")
            .await;
        drop(socket);
    });
    let error = reqwest::Client::new()
        .get(format!("http://{address}/"))
        .send()
        .await
        .unwrap_err();
    let mapped = map_reqwest_error(error);
    assert!(
        matches!(
            mapped.kind(),
            HttpErrorKind::Request | HttpErrorKind::Interrupted
        ),
        "expected retryable Request/Interrupted, got {:?}",
        mapped.kind()
    );
    assert!(!format!("{mapped:?}").contains(&address.to_string()));
    partial.abort();

    // Abrupt reset: an io ConnectionReset must become Interrupted (also retryable), not Unknown.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let reset = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buffer = [0u8; 1024];
        let _ = socket.read(&mut buffer).await;
        let _ = socket.set_linger(Some(std::time::Duration::ZERO));
        drop(socket);
    });
    let error = reqwest::Client::new()
        .get(format!("http://{address}/"))
        .send()
        .await
        .unwrap_err();
    let mapped = map_reqwest_error(error);
    assert!(
        matches!(
            mapped.kind(),
            HttpErrorKind::Interrupted | HttpErrorKind::Request | HttpErrorKind::Connect
        ),
        "expected a classified reset, got {:?}",
        mapped.kind()
    );
    assert_ne!(mapped.kind(), HttpErrorKind::Unknown);
    reset.await.unwrap();
}

// --- content hashes ---

use crate::content_hash::{EMPTY_SHA256, sha256_hex};

#[tokio::test]
async fn send_stores_and_exposes_the_content_hash_for_single_part_and_empty_objects() {
    let origin = test_origin(None, 1024);
    let mut file = leaf("notes.txt", Metadata::new());
    let stored = origin.put(&mut file, &ObjectId::from("")).await.unwrap();
    origin
        .send(&stored, bytes_stream(&[b"hello", b" s3"]))
        .await
        .unwrap();

    let expected = sha256_hex(b"hello s3");
    let got = origin.get(&ObjectId::from("notes.txt")).await.unwrap();
    assert_eq!(
        got.get_meta().unwrap().content_hash.as_deref(),
        Some(expected.as_str())
    );
    let listed = origin.list(&ObjectId::from("")).await.unwrap();
    let entry = listed.iter().find(|o| o.get_name() == "notes.txt").unwrap();
    assert_eq!(
        entry.get_meta().unwrap().content_hash.as_deref(),
        Some(expected.as_str())
    );

    let mut empty = leaf("empty.txt", Metadata::new());
    let stored_empty = origin.put(&mut empty, &ObjectId::from("")).await.unwrap();
    assert_eq!(
        stored_empty.get_meta().unwrap().content_hash.as_deref(),
        Some(EMPTY_SHA256)
    );
    origin
        .send(&stored_empty, bytes_stream(&[b""]))
        .await
        .unwrap();
    let got_empty = origin.get(&ObjectId::from("empty.txt")).await.unwrap();
    assert_eq!(
        got_empty.get_meta().unwrap().content_hash.as_deref(),
        Some(EMPTY_SHA256)
    );
}

#[tokio::test]
async fn objects_without_a_sha256_value_report_none_not_an_md5_or_opaque_etag() {
    let store = Arc::new(InMemory::new());
    store
        .put(
            &StorePath::parse("external.txt").unwrap(),
            PutPayload::from_static(b"external"),
        )
        .await
        .unwrap();
    let origin = OriginS3::from_store(store, None, 1024).unwrap();
    let got = origin.get(&ObjectId::from("external.txt")).await.unwrap();
    assert_eq!(got.get_meta().unwrap().content_hash, None);
    let listed = origin.list(&ObjectId::from("")).await.unwrap();
    let entry = listed
        .iter()
        .find(|o| o.get_name() == "external.txt")
        .unwrap();
    assert_eq!(entry.get_meta().unwrap().content_hash, None);
}

#[test]
fn only_a_genuinely_sha256_shaped_etag_is_accepted() {
    let sha = "ab".repeat(32);
    assert_eq!(
        content_hash_from_etag(&format!("\"{sha}\"")),
        Some(sha.clone())
    );
    assert_eq!(
        content_hash_from_etag(&format!("W/\"{}\"", sha.to_ascii_uppercase())),
        Some(sha.clone())
    );
    assert_eq!(
        content_hash_from_etag(&format!("sha256:{sha}")),
        Some(sha.clone())
    );
    // MD5 ETag (32 hex) and multipart ETag (`<md5>-<parts>`) are not content hashes.
    assert_eq!(
        content_hash_from_etag("\"5d41402abc4b2a76b9719d911017c592\""),
        None
    );
    assert_eq!(
        content_hash_from_etag("\"5d41402abc4b2a76b9719d911017c592-3\""),
        None
    );
    assert_eq!(content_hash_from_etag("opaque"), None);
}

#[tokio::test]
async fn multipart_send_verifies_a_supplied_hash_and_never_stores_a_wrong_one() {
    let origin = test_origin(None, 8);
    let mut file = leaf("big.bin", Metadata::new());
    let stored = origin.put(&mut file, &ObjectId::from("")).await.unwrap();
    let matching = sha256_hex(b"abcdefghijklmnopqrstuvw");

    let mut matching_meta = Metadata::new();
    matching_meta.set_content_hash(matching.clone());
    let mut matching_obj = stored.clone();
    matching_obj.set_meta(matching_meta);
    origin
        .send(
            &matching_obj,
            bytes_stream(&[b"abcdefgh", b"ijkl", b"mnopqrstuvw"]),
        )
        .await
        .unwrap();
    let got = origin.get(&ObjectId::from("big.bin")).await.unwrap();
    assert_eq!(
        got.get_meta().unwrap().content_hash.as_deref(),
        Some(matching.as_str())
    );

    // A supplied hash that does not match the streamed bytes aborts the upload and keeps the
    // existing object and its valid hash.
    let mut wrong_meta = Metadata::new();
    wrong_meta.set_content_hash(sha256_hex(b"something else"));
    let mut wrong_obj = stored.clone();
    wrong_obj.set_meta(wrong_meta);
    let error = origin
        .send(
            &wrong_obj,
            bytes_stream(&[b"abcdefgh", b"ijkl", b"mnopqrstuvw"]),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&error, VaultError::OriginError(message) if message.contains("content hash mismatch")),
        "{error:?}"
    );
    let after = origin.get(&ObjectId::from("big.bin")).await.unwrap();
    assert_eq!(
        after.get_meta().unwrap().content_hash.as_deref(),
        Some(matching.as_str())
    );
    assert_eq!(
        collect(origin.fetch(&ObjectId::from("big.bin")).await.unwrap()).await,
        b"abcdefghijklmnopqrstuvw"
    );

    // Without a supplied hash, a multipart upload stores none (metadata is fixed at start).
    let mut no_hash = leaf("nohash.bin", Metadata::new());
    origin.put(&mut no_hash, &ObjectId::from("")).await.unwrap();
    let mut no_hash_meta = Metadata::new();
    no_hash_meta.clear_content_hash();
    no_hash.set_meta(no_hash_meta);
    origin
        .send(&no_hash, bytes_stream(&[b"abcdefgh", b"ijkl"]))
        .await
        .unwrap();
    let got = origin.get(&ObjectId::from("nohash.bin")).await.unwrap();
    assert_eq!(got.get_meta().unwrap().content_hash, None);
}

#[tokio::test]
async fn single_part_send_replaces_a_wrong_supplied_hash_with_the_actual_one() {
    let origin = test_origin(None, 1024);
    let mut file = leaf("small.txt", Metadata::new());
    let mut stored = origin.put(&mut file, &ObjectId::from("")).await.unwrap();
    let mut wrong = Metadata::new();
    wrong.set_content_hash(sha256_hex(b"wrong"));
    stored.set_meta(wrong);
    origin
        .send(&stored, bytes_stream(&[b"small"]))
        .await
        .unwrap();
    let got = origin.get(&ObjectId::from("small.txt")).await.unwrap();
    assert_eq!(
        got.get_meta().unwrap().content_hash.as_deref(),
        Some(sha256_hex(b"small").as_str())
    );
}

#[tokio::test]
async fn fs_s3_sync_treats_same_content_with_a_different_mtime_as_unchanged() {
    let fs_dir = tempdir().unwrap();
    let src_path = fs_dir.path().join("a.txt");
    std::fs::write(&src_path, b"same bytes").unwrap();
    let local = Vault::from_parts(
        "local".to_string(),
        Arc::new(OriginFileSystem::new(fs_dir.path().to_path_buf())),
        ObjectId::default(),
    )
    .unwrap();
    let remote = Vault::from_parts(
        "remote".to_string(),
        Arc::new(test_origin(None, 1024)),
        ObjectId::default(),
    )
    .unwrap();
    let root = ObjectId::default();

    let first = local
        .push(&root, remote.get_origin().as_ref())
        .await
        .unwrap();
    assert_eq!(first.copied.len(), 1);
    let remote_meta = remote.get_fresh("a.txt").await.unwrap().get_meta().unwrap();
    assert_eq!(
        remote_meta.content_hash.as_deref(),
        Some(sha256_hex(b"same bytes").as_str())
    );

    let original = std::fs::metadata(&src_path).unwrap().modified().unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&src_path)
        .unwrap()
        .set_modified(original + std::time::Duration::from_secs(60))
        .unwrap();
    let second = local
        .push(&root, remote.get_origin().as_ref())
        .await
        .unwrap();
    assert!(second.copied.is_empty(), "{second:?}");
    assert_eq!(second.unchanged, 1);
    assert!(second.conflicts.is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn fs_s3_sync_copies_a_same_size_same_mtime_content_change() {
    let fs_dir = tempdir().unwrap();
    let src_path = fs_dir.path().join("a.txt");
    std::fs::write(&src_path, b"aaaa").unwrap();
    let local = Vault::from_parts(
        "local".to_string(),
        Arc::new(OriginFileSystem::new(fs_dir.path().to_path_buf())),
        ObjectId::default(),
    )
    .unwrap();
    let remote = Vault::from_parts(
        "remote".to_string(),
        Arc::new(test_origin(None, 1024)),
        ObjectId::default(),
    )
    .unwrap();
    let root = ObjectId::default();

    local
        .push(&root, remote.get_origin().as_ref())
        .await
        .unwrap();
    let original = std::fs::metadata(&src_path).unwrap().modified().unwrap();
    std::fs::write(&src_path, b"bbbb").unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&src_path)
        .unwrap()
        .set_modified(original)
        .unwrap();

    let report = local
        .push(&root, remote.get_origin().as_ref())
        .await
        .unwrap();
    assert_eq!(report.copied, vec![ObjectId::from("a.txt")], "{report:?}");
    let remote_meta = remote.get_fresh("a.txt").await.unwrap().get_meta().unwrap();
    assert_eq!(
        remote_meta.content_hash.as_deref(),
        Some(sha256_hex(b"bbbb").as_str())
    );
}
