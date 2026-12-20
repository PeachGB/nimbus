use super::*;
use crate::auth::Auth;
use nimbus_vault::{
    object::Metadata,
    origin::{
        Origin,
        fs::OriginFileSystem,
        http::{HttpAuth, OriginHTTP},
    },
};
use std::sync::Arc;

fn fs_vault(name: &str, root: std::path::PathBuf) -> Vault {
    Vault::from_parts(
        name.to_string(),
        Arc::new(OriginFileSystem::new(root)),
        ObjectId::from(""),
    )
    .unwrap()
}

fn state_for(vault: Vault, read_only: bool, auth: Auth) -> AppState {
    let mut vaults = HashMap::new();
    vaults.insert(vault.get_name().clone(), vault);
    AppState::from_parts(vaults, read_only, auth)
}

async fn spawn(state: AppState) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = router(state);
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{address}")
}

fn origin_for(base: &str, vault: &str) -> OriginHTTP {
    OriginHTTP::new(
        format!("{base}{VAULT_PREFIX}/{vault}"),
        "/fetch/{id}".to_string(),
        "/list/{id}".to_string(),
        "/get/{id}".to_string(),
        "/put/{id}".to_string(),
        "/send/{id}".to_string(),
        "/delete/{id}".to_string(),
    )
}

fn leaf(name: &str) -> Object {
    Object::Leaf {
        name: name.to_string(),
        id: ObjectId::from(name),
        meta: Metadata::new(),
    }
}

async fn collect(stream: nimbus_vault::origin::ByteStream) -> Vec<u8> {
    stream
        .fold(Vec::new(), |mut acc, chunk| async move {
            acc.extend_from_slice(&chunk.unwrap());
            acc
        })
        .await
}

#[tokio::test]
async fn an_http_origin_can_read_a_served_vault() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("docs")).unwrap();
    std::fs::write(dir.path().join("docs/notes.txt"), b"hello").unwrap();

    let base = spawn(state_for(
        fs_vault("photos", dir.path().to_path_buf()),
        false,
        Auth::None,
    ))
    .await;
    let origin = origin_for(&base, "photos");

    let root = origin.list(&ObjectId::from("")).await.unwrap();
    assert_eq!(root.len(), 1);
    assert_eq!(root[0].get_name(), "docs");

    let object = origin.get(&ObjectId::from("docs/notes.txt")).await.unwrap();
    assert_eq!(object.get_name(), "notes.txt");
    assert!(matches!(object, Object::Leaf { .. }));

    let payload = collect(
        origin
            .fetch(&ObjectId::from("docs/notes.txt"))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(payload, b"hello");
}

#[tokio::test]
async fn an_http_origin_can_write_to_a_served_vault() {
    let dir = tempfile::tempdir().unwrap();
    let base = spawn(state_for(
        fs_vault("photos", dir.path().to_path_buf()),
        false,
        Auth::None,
    ))
    .await;
    let origin = origin_for(&base, "photos");

    let stored = origin
        .put(&mut leaf("notes.txt"), &ObjectId::from(""))
        .await
        .unwrap();
    assert_eq!(stored.get_name(), "notes.txt");
    assert!(dir.path().join("notes.txt").is_file());

    let payload = futures::stream::once(async { Ok(bytes_of("written by the daemon")) }).boxed();
    origin.send(&stored, payload).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("notes.txt")).unwrap(),
        "written by the daemon"
    );

    origin.delete(&ObjectId::from("notes.txt")).await.unwrap();
    assert!(!dir.path().join("notes.txt").exists());
}

fn bytes_of(text: &str) -> bytes::Bytes {
    bytes::Bytes::copy_from_slice(text.as_bytes())
}

#[tokio::test]
async fn a_client_rooted_at_the_default_slash_can_write_to_the_root() {
    let dir = tempfile::tempdir().unwrap();
    let base = spawn(state_for(
        fs_vault("photos", dir.path().to_path_buf()),
        false,
        Auth::None,
    ))
    .await;
    let origin = origin_for(&base, "photos");

    let stored = origin
        .put(&mut leaf("notes.txt"), &ObjectId::default())
        .await
        .unwrap();

    assert_eq!(stored.get_name(), "notes.txt");
    assert!(dir.path().join("notes.txt").is_file());
}

#[tokio::test]
async fn the_vault_root_is_reachable_however_the_client_spells_it() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
    let base = spawn(state_for(
        fs_vault("photos", dir.path().to_path_buf()),
        false,
        Auth::None,
    ))
    .await;
    let client = reqwest::Client::new();

    for url in [
        format!("{base}{VAULT_PREFIX}/photos/list"),
        format!("{base}{VAULT_PREFIX}/photos/list/"),
        format!("{base}{VAULT_PREFIX}/photos/list//"),
    ] {
        let response = client.get(&url).send().await.unwrap();
        assert_eq!(response.status(), 200, "{url}");
        let objects: Vec<Object> = response.json().await.unwrap();
        assert_eq!(objects.len(), 1, "{url}");
    }
}

#[tokio::test]
async fn the_index_lists_the_served_vaults() {
    let dir = tempfile::tempdir().unwrap();
    let base = spawn(state_for(
        fs_vault("photos", dir.path().to_path_buf()),
        false,
        Auth::None,
    ))
    .await;

    let names: Vec<String> = reqwest::get(format!("{base}{VAULT_PREFIX}"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(names, vec!["photos".to_string()]);
}

#[tokio::test]
async fn an_unknown_vault_is_a_404() {
    let dir = tempfile::tempdir().unwrap();
    let base = spawn(state_for(
        fs_vault("photos", dir.path().to_path_buf()),
        false,
        Auth::None,
    ))
    .await;

    let response = reqwest::get(format!("{base}{VAULT_PREFIX}/nope/list"))
        .await
        .unwrap();

    assert_eq!(response.status(), 404);
}

#[tokio::test]
async fn a_missing_object_is_a_404_so_the_client_sees_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let base = spawn(state_for(
        fs_vault("photos", dir.path().to_path_buf()),
        false,
        Auth::None,
    ))
    .await;
    let origin = origin_for(&base, "photos");

    let error = origin
        .get(&ObjectId::from("missing.txt"))
        .await
        .unwrap_err();

    assert!(
        matches!(error, VaultError::NotFound(_)),
        "expected NotFound, got {error:?}"
    );
}

#[tokio::test]
async fn a_read_only_daemon_still_serves_reads() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
    let base = spawn(state_for(
        fs_vault("photos", dir.path().to_path_buf()),
        true,
        Auth::None,
    ))
    .await;
    let origin = origin_for(&base, "photos");

    assert_eq!(origin.list(&ObjectId::from("")).await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_read_only_daemon_refuses_every_write() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
    let base = spawn(state_for(
        fs_vault("photos", dir.path().to_path_buf()),
        true,
        Auth::None,
    ))
    .await;
    let client = reqwest::Client::new();

    for (method, url) in [
        (
            reqwest::Method::PUT,
            format!("{base}{VAULT_PREFIX}/photos/put/"),
        ),
        (
            reqwest::Method::PUT,
            format!("{base}{VAULT_PREFIX}/photos/send/a.txt"),
        ),
        (
            reqwest::Method::DELETE,
            format!("{base}{VAULT_PREFIX}/photos/delete/a.txt"),
        ),
    ] {
        let response = client
            .request(method, &url)
            .json(&leaf("b.txt"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 403, "{url}");
    }
    assert!(dir.path().join("a.txt").exists());
}

#[tokio::test]
async fn a_protected_daemon_refuses_requests_without_the_token() {
    let dir = tempfile::tempdir().unwrap();
    let base = spawn(state_for(
        fs_vault("photos", dir.path().to_path_buf()),
        false,
        Auth::Bearer {
            token: "s3cr3t".into(),
        },
    ))
    .await;

    let response = reqwest::get(format!("{base}{VAULT_PREFIX}/photos/list"))
        .await
        .unwrap();

    assert_eq!(response.status(), 401);
    assert_eq!(response.headers()["www-authenticate"], "Bearer");
}

#[tokio::test]
async fn a_protected_daemon_refuses_a_wrong_token() {
    let dir = tempfile::tempdir().unwrap();
    let base = spawn(state_for(
        fs_vault("photos", dir.path().to_path_buf()),
        false,
        Auth::Bearer {
            token: "s3cr3t".into(),
        },
    ))
    .await;

    let response = reqwest::Client::new()
        .get(format!("{base}{VAULT_PREFIX}/photos/list"))
        .bearer_auth("nope")
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), 401);
    assert_eq!(response.headers()["www-authenticate"], "Bearer");
}

#[tokio::test]
async fn a_protected_daemon_serves_requests_carrying_the_token() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
    let base = spawn(state_for(
        fs_vault("photos", dir.path().to_path_buf()),
        false,
        Auth::Bearer {
            token: "s3cr3t".into(),
        },
    ))
    .await;

    let response = reqwest::Client::new()
        .get(format!("{base}{VAULT_PREFIX}/photos/list"))
        .bearer_auth("s3cr3t")
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), 200);
}

#[tokio::test]
async fn a_vault_configured_with_the_token_can_use_a_protected_daemon() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
    let base = spawn(state_for(
        fs_vault("photos", dir.path().to_path_buf()),
        false,
        Auth::Bearer {
            token: "s3cr3t".into(),
        },
    ))
    .await;

    let origin = origin_for(&base, "photos")
        .with_auth(&HttpAuth::Bearer {
            token: Some("s3cr3t".into()),
            token_env: None,
            token_file: None,
        })
        .unwrap();

    assert_eq!(origin.list(&ObjectId::from("")).await.unwrap().len(), 1);

    let error = origin_for(&base, "photos")
        .list(&ObjectId::from(""))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("401"), "{error}");
    assert!(error.contains("origin_config.auth"), "{error}");
}

#[tokio::test]
async fn health_answers_without_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let base = spawn(state_for(
        fs_vault("photos", dir.path().to_path_buf()),
        false,
        Auth::Bearer {
            token: "s3cr3t".into(),
        },
    ))
    .await;

    let response = reqwest::get(format!("{base}/health")).await.unwrap();

    assert_eq!(response.status(), 200);
    assert_eq!(response.text().await.unwrap(), "ok");
}

#[test]
fn ordinary_ids_are_accepted_unchanged() {
    assert_eq!(
        object_id("docs/2024/notes.txt").unwrap(),
        ObjectId::from("docs/2024/notes.txt")
    );
    assert_eq!(object_id("notes.txt").unwrap(), ObjectId::from("notes.txt"));
    assert_eq!(object_id("/docs").unwrap(), ObjectId::from("/docs"));
}

#[test]
fn ids_that_climb_out_of_the_vault_are_refused() {
    for raw in [
        "../etc/passwd",
        "docs/../../etc/passwd",
        "..",
        "docs/..",
        "..\\windows",
    ] {
        assert!(
            matches!(object_id(raw), Err(ApiError::InvalidId(_))),
            "{raw} should have been refused"
        );
    }
}

#[test]
fn repeated_leading_slashes_are_collapsed_into_one() {
    assert_eq!(
        object_id("//notes.txt").unwrap(),
        ObjectId::from("/notes.txt")
    );
    assert_eq!(
        object_id("///etc/passwd").unwrap(),
        ObjectId::from("/etc/passwd")
    );
}

#[test]
fn ids_with_a_null_byte_are_refused() {
    assert!(matches!(
        object_id("notes\0.txt"),
        Err(ApiError::InvalidId(_))
    ));
}

// --- regressions: hostile names, special characters in ids ---

#[tokio::test]
async fn put_with_a_name_that_escapes_the_vault_is_a_400_and_creates_nothing() {
    let outer = tempfile::tempdir().unwrap();
    let root = outer.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    let base = spawn(state_for(fs_vault("v", root.clone()), false, Auth::None)).await;

    let client = reqwest::Client::new();
    for name in ["../escaped.txt", "a/b", ".."] {
        let response = client
            .put(format!("{base}{VAULT_PREFIX}/v/put/"))
            .json(&leaf(name))
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            reqwest::StatusCode::BAD_REQUEST,
            "{name:?}"
        );
    }
    assert!(!outer.path().join("escaped.txt").exists());
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
}

#[tokio::test]
async fn names_with_url_special_characters_round_trip_through_the_daemon() {
    // The scan's reproduction: sending `a#b` used to overwrite the unrelated object `a`.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a"), b"original").unwrap();
    let base = spawn(state_for(
        fs_vault("v", dir.path().to_path_buf()),
        false,
        Auth::None,
    ))
    .await;
    let origin = origin_for(&base, "v");

    for name in ["a#b", "a?b", "50%", "sp ace", "ñandú"] {
        // Windows doesn't allow `?` in a file name, so the fs origin refuses to store it there.
        if cfg!(windows) && name == "a?b" {
            continue;
        }
        let stored = origin
            .put(&mut leaf(name), &ObjectId::from(""))
            .await
            .unwrap_or_else(|e| panic!("put {name:?}: {e}"));
        let body = format!("contents of {name}");
        let payload: nimbus_vault::origin::ByteStream = Box::pin(futures::stream::once({
            let body = body.clone();
            async move { Ok(bytes::Bytes::from(body)) }
        }));
        origin.send(&stored, payload).await.unwrap();

        assert_eq!(
            std::fs::read(dir.path().join(name)).unwrap(),
            body.as_bytes()
        );
        let fetched = collect(origin.fetch(&ObjectId::from(name)).await.unwrap()).await;
        assert_eq!(fetched, body.as_bytes(), "{name:?}");
    }
    assert_eq!(std::fs::read(dir.path().join("a")).unwrap(), b"original");
}

// --- regressions: modification times travel with the contents ---

#[tokio::test]
async fn send_applies_the_modified_header_and_pushing_twice_is_a_no_op() {
    let local_dir = tempfile::tempdir().unwrap();
    let served_dir = tempfile::tempdir().unwrap();
    std::fs::write(local_dir.path().join("notes.txt"), b"hello").unwrap();
    let base = spawn(state_for(
        fs_vault("v", served_dir.path().to_path_buf()),
        false,
        Auth::None,
    ))
    .await;
    let remote = origin_for(&base, "v");
    let local = fs_vault("local", local_dir.path().to_path_buf());
    let root = ObjectId::from("");

    let first = local.push(&root, &remote).await.unwrap();
    assert_eq!(first.copied.len(), 1);
    let source_time = std::fs::metadata(local_dir.path().join("notes.txt"))
        .unwrap()
        .modified()
        .unwrap();
    let served_time = std::fs::metadata(served_dir.path().join("notes.txt"))
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(source_time, served_time);

    let second = local.push(&root, &remote).await.unwrap();
    assert!(second.copied.is_empty(), "{second:?}");
    assert_eq!(second.unchanged, 1);
}

#[tokio::test]
async fn send_with_a_malformed_modified_header_is_a_400() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), b"keep").unwrap();
    let base = spawn(state_for(
        fs_vault("v", dir.path().to_path_buf()),
        false,
        Auth::None,
    ))
    .await;
    let response = reqwest::Client::new()
        .put(format!("{base}{VAULT_PREFIX}/v/send/a.txt"))
        .header(nimbus_vault::MODIFIED_HEADER, "yesterday")
        .body("new")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
    assert_eq!(std::fs::read(dir.path().join("a.txt")).unwrap(), b"keep");
}

#[cfg(unix)]
#[tokio::test]
async fn rename_route_moves_an_object_natively() {
    use std::os::unix::fs::MetadataExt;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("docs/deep")).unwrap();
    std::fs::write(dir.path().join("docs/deep/a#1.txt"), b"x").unwrap();
    std::fs::create_dir(dir.path().join("archive")).unwrap();
    let inode = std::fs::metadata(dir.path().join("docs")).unwrap().ino();
    let base = spawn(state_for(
        fs_vault("v", dir.path().to_path_buf()),
        false,
        Auth::None,
    ))
    .await;
    let origin = origin_for(&base, "v")
        .with_rename_url(Some("/rename/{id}".to_string()))
        .unwrap();

    let moved = origin
        .rename(
            &ObjectId::from("docs"),
            &ObjectId::from("archive"),
            "old docs",
        )
        .await
        .unwrap();
    assert_eq!(moved.get_name(), "old docs");
    let target = dir.path().join("archive/old docs");
    assert_eq!(std::fs::metadata(&target).unwrap().ino(), inode);
    assert!(target.join("deep/a#1.txt").exists());
}

#[tokio::test]
async fn rename_route_rejects_hostile_names_and_destinations() {
    let outer = tempfile::tempdir().unwrap();
    let root = outer.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("a.txt"), b"x").unwrap();
    let base = spawn(state_for(fs_vault("v", root.clone()), false, Auth::None)).await;
    let client = reqwest::Client::new();

    for body in [
        serde_json::json!({"destination": "", "name": "../out.txt"}),
        serde_json::json!({"destination": "../", "name": "out.txt"}),
    ] {
        let response = client
            .post(format!("{base}{VAULT_PREFIX}/v/rename/a.txt"))
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            reqwest::StatusCode::BAD_REQUEST,
            "{body}"
        );
    }
    assert!(root.join("a.txt").exists());
    assert!(!outer.path().join("out.txt").exists());
}

#[tokio::test]
async fn rename_route_is_refused_when_read_only() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), b"x").unwrap();
    let base = spawn(state_for(
        fs_vault("v", dir.path().to_path_buf()),
        true,
        Auth::None,
    ))
    .await;
    let response = reqwest::Client::new()
        .post(format!("{base}{VAULT_PREFIX}/v/rename/a.txt"))
        .json(&serde_json::json!({"destination": "", "name": "b.txt"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::FORBIDDEN);
    assert!(dir.path().join("a.txt").exists());
}

// --- regression: malformed requests that aren't about ids are BadRequest, not InvalidId ---

#[test]
fn a_malformed_modified_header_is_a_bad_request() {
    let mut headers = HeaderMap::new();
    headers.insert(nimbus_vault::MODIFIED_HEADER, "yesterday".parse().unwrap());
    match modified_header(&headers) {
        Err(ApiError::BadRequest(reason)) => {
            assert!(reason.contains(nimbus_vault::MODIFIED_HEADER), "{reason}")
        }
        other => panic!("expected BadRequest, got {other:?}"),
    }
}

#[test]
fn a_valid_or_absent_modified_header_parses() {
    assert!(matches!(modified_header(&HeaderMap::new()), Ok(None)));
    let mut headers = HeaderMap::new();
    headers.insert(
        nimbus_vault::MODIFIED_HEADER,
        "2026-01-02T03:04:05.123456789Z".parse().unwrap(),
    );
    let parsed = modified_header(&headers).unwrap().unwrap();
    assert_eq!(parsed.to_rfc3339(), "2026-01-02T03:04:05.123456789+00:00");
}

#[tokio::test]
async fn bad_request_and_invalid_id_both_answer_400_with_their_reason() {
    use axum::response::IntoResponse;
    for error in [
        ApiError::BadRequest("bad header".to_string()),
        ApiError::InvalidId("bad id".to_string()),
    ] {
        assert_eq!(
            error.into_response().status(),
            axum::http::StatusCode::BAD_REQUEST
        );
    }
}

/// The recommended topology for encryption at rest: the crypt origin on the client, pointed at
/// a daemon that serves a plain fs vault. The daemon only ever stores and serves ciphertext.
#[tokio::test]
async fn a_client_side_crypt_vault_over_the_daemon_stores_only_ciphertext() {
    use futures::TryStreamExt;
    use nimbus_vault::{
        crypt::{CryptError, CryptKey},
        origin::crypt::OriginCrypt,
    };
    let dir = tempfile::tempdir().unwrap();
    let base = spawn(state_for(
        fs_vault("store", dir.path().to_path_buf()),
        false,
        Auth::None,
    ))
    .await;
    let key = CryptKey::generate().unwrap();
    let client = OriginCrypt::new(Box::new(origin_for(&base, "store")), key.clone());
    let secret = b"PLAINTEXT-THE-SERVER-MUST-NOT-SEE".repeat(3000);

    let stored = client
        .put(&mut leaf("secret.txt"), &ObjectId::default())
        .await
        .unwrap();
    client
        .send(
            &stored,
            futures::stream::iter([Ok(bytes::Bytes::from(secret.clone()))]).boxed(),
        )
        .await
        .unwrap();

    // The client reads plaintext, with plaintext sizes, and never sees the marker.
    let read: Vec<bytes::Bytes> = client
        .fetch(&stored.get_id())
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(read.concat(), secret);
    let listed = client.list(&ObjectId::default()).await.unwrap();
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(
        listed[0].get_meta().unwrap().size,
        Some(secret.len() as u64)
    );

    // The daemon's disk, and what it serves to anyone without the key, is ciphertext.
    for entry in std::fs::read_dir(dir.path()).unwrap() {
        let bytes = std::fs::read(entry.unwrap().path()).unwrap();
        assert!(!bytes.windows(33).any(|w| w == &secret[..33]));
    }
    let raw: Vec<bytes::Bytes> = origin_for(&base, "store")
        .fetch(&stored.get_id())
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert!(raw.concat().starts_with(b"NMBC"));

    // Another key is refused before it writes anything.
    let other = OriginCrypt::new(
        Box::new(origin_for(&base, "store")),
        CryptKey::generate().unwrap(),
    );
    let error = other.list(&ObjectId::default()).await.unwrap_err();
    assert!(
        matches!(error, VaultError::Crypt(CryptError::WrongKey)),
        "{error:?}"
    );
}

/// A daemon serving a crypt vault takes ids from its clients, dot segments included: none of
/// them may reach the vault's key marker.
#[tokio::test]
async fn a_client_cannot_reach_the_marker_of_a_crypt_vault_the_daemon_serves() {
    use nimbus_vault::{crypt::CryptKey, origin::crypt::OriginCrypt};
    let dir = tempfile::tempdir().unwrap();
    let key = CryptKey::generate().unwrap();
    let crypt = OriginCrypt::new(
        Box::new(OriginFileSystem::new(dir.path().to_path_buf())),
        key.clone(),
    );
    let vault =
        Vault::from_parts("secret".to_string(), Arc::new(crypt), ObjectId::from("")).unwrap();
    let base = spawn(state_for(vault, false, Auth::None)).await;
    let client = origin_for(&base, "secret");

    // A first write through the daemon creates the marker.
    let stored = client
        .put(&mut leaf("a.txt"), &ObjectId::default())
        .await
        .unwrap();
    client
        .send(
            &stored,
            futures::stream::iter([Ok(bytes::Bytes::from_static(b"a"))]).boxed(),
        )
        .await
        .unwrap();
    let marker = dir.path().join(".nimbus-crypt");
    let before = std::fs::read(&marker).unwrap();

    // Raw requests, as an attacker would send them: a client library resolves `./` before
    // sending, but an encoded slash reaches the daemon (and the origin) as `./.nimbus-crypt`.
    let http = reqwest::Client::new();
    // Refused as a conflict (409), the client's mistake, not a server error.
    for spelling in [
        ".nimbus-crypt",
        ".%2F.nimbus-crypt",
        ".%2F%2F.nimbus-crypt",
        "%2E%2F.nimbus-crypt",
        ".NIMBUS-CRYPT",
        ".%5C.nimbus-crypt",
        ".nimbus-crypt.",
    ] {
        let url = |op: &str| format!("{base}{VAULT_PREFIX}/secret/{op}/{spelling}");
        // Delete reaches the guard before any lookup: always a 409.
        let deleted = http.delete(url("delete")).send().await.unwrap();
        assert_eq!(deleted.status(), 409, "delete of {spelling}");
        let sent = http.put(url("send")).body("x").send().await.unwrap();
        // The daemon looks the object up before sending to it. Where a case or trailing-dot
        // spelling names no file, that is a 404 (the marker isn't reachable either way); where
        // it does name the marker (a case spelling on macOS and Windows), the guard says 409.
        let only_another_spelling =
            spelling.chars().any(|c| c.is_ascii_uppercase()) || spelling.ends_with('.');
        if only_another_spelling && sent.status() == 404 {
            continue;
        }
        // On Windows a name can't end in a dot, so the fs origin refuses that id during the
        // lookup, before the guard: a 400 for an invalid id, without the guard's message.
        if cfg!(windows) && spelling.ends_with('.') && sent.status() == 400 {
            continue;
        }
        assert_eq!(sent.status(), 409, "send to {spelling}");
        let body = sent.text().await.unwrap();
        assert!(body.contains("reserved by nimbus-crypt"), "{body}");
    }

    assert_eq!(std::fs::read(&marker).unwrap(), before);
    let again = OriginCrypt::new(
        Box::new(OriginFileSystem::new(dir.path().to_path_buf())),
        key,
    );
    assert_eq!(again.list(&ObjectId::default()).await.unwrap().len(), 1);
}

// --- GET /jobs ---

#[tokio::test]
async fn the_jobs_route_is_empty_with_no_configured_jobs() {
    let dir = tempfile::tempdir().unwrap();
    let base = spawn(state_for(
        fs_vault("photos", dir.path().to_path_buf()),
        false,
        Auth::None,
    ))
    .await;

    let response = reqwest::get(format!("{base}/jobs")).await.unwrap();

    assert_eq!(response.status(), 200);
    let jobs: serde_json::Value = response.json().await.unwrap();
    assert_eq!(jobs, serde_json::json!([]));
}

#[tokio::test]
async fn jobs_requires_credentials_while_health_stays_open() {
    let dir = tempfile::tempdir().unwrap();
    let base = spawn(state_for(
        fs_vault("photos", dir.path().to_path_buf()),
        false,
        Auth::Bearer {
            token: "s3cr3t".into(),
        },
    ))
    .await;

    let unauthorised = reqwest::get(format!("{base}/jobs")).await.unwrap();
    assert_eq!(unauthorised.status(), 401);
    assert_eq!(unauthorised.headers()["www-authenticate"], "Bearer");

    let authorised = reqwest::Client::new()
        .get(format!("{base}/jobs"))
        .bearer_auth("s3cr3t")
        .send()
        .await
        .unwrap();
    assert_eq!(authorised.status(), 200);
    assert_eq!(
        authorised.json::<serde_json::Value>().await.unwrap(),
        serde_json::json!([])
    );

    let health = reqwest::get(format!("{base}/health")).await.unwrap();
    assert_eq!(health.status(), 200);
    assert_eq!(health.text().await.unwrap(), "ok");
}

#[tokio::test]
async fn the_jobs_route_serves_the_scheduled_job_status_and_report() {
    use crate::{
        auth::AuthConfig,
        config::{Config, Direction, JobConfig},
        scheduler::Scheduler,
    };
    let dir = tempfile::tempdir().unwrap();
    let vault_root = dir.path().join("vault");
    let remote_root = dir.path().join("remote");
    std::fs::create_dir_all(&vault_root).unwrap();
    std::fs::create_dir_all(&remote_root).unwrap();
    std::fs::write(vault_root.join("notes.txt"), b"hello").unwrap();
    let remote = dir.path().join("remote.toml");
    std::fs::write(
        &remote,
        toml::to_string(&nimbus_vault::config::OriginConfig::Fs {
            root: remote_root.clone(),
        })
        .unwrap(),
    )
    .unwrap();

    let state = state_for(fs_vault("photos", vault_root), false, Auth::None);
    let config = Config {
        vaults_path: dir.path().to_path_buf(),
        bind: "127.0.0.1:0".parse().unwrap(),
        read_only: false,
        auth: AuthConfig::None,
        tls: None,
        allow_insecure_http: false,
        access: None,
        jobs: vec![JobConfig {
            name: "nightly-photos".to_string(),
            vault: "photos".to_string(),
            remote,
            direction: Direction::Push.to_string(),
            schedule: "0 3 * * *".to_string(),
            force: false,
        }],
    };
    let scheduler = Scheduler::start(&config, &state).unwrap();
    assert!(scheduler.trigger("nightly-photos"));
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let status = state.jobs().snapshot().remove(0);
        if status.report.is_some() && !status.running {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for the job run: {status:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }

    let base = spawn(state).await;
    let response = reqwest::get(format!("{base}/jobs")).await.unwrap();
    assert_eq!(response.status(), 200);
    let jobs: serde_json::Value = response.json().await.unwrap();
    let job = &jobs[0];

    assert_eq!(job["name"], "nightly-photos");
    assert_eq!(job["vault"], "photos");
    assert_eq!(job["direction"], "push");
    assert_eq!(job["schedule"], "0 3 * * *");
    assert_eq!(job["force"], false);
    assert_eq!(job["state"], "scheduled");
    assert_eq!(job["running"], false);
    assert_eq!(job["skipped_runs"], 0);
    let next_run = job["next_run"].as_str().expect("next_run is RFC 3339");
    chrono::DateTime::parse_from_rfc3339(next_run).expect("next_run parses as RFC 3339");
    let started = job["last_started"].as_str().expect("last_started set");
    chrono::DateTime::parse_from_rfc3339(started).expect("last_started parses");
    let finished = job["last_finished"].as_str().expect("last_finished set");
    chrono::DateTime::parse_from_rfc3339(finished).expect("last_finished parses");
    assert!(job["duration_ms"].as_u64().is_some());
    assert!(job["error"].is_null());
    assert_eq!(job["report"]["copied"], 1);
    assert_eq!(job["report"]["unchanged"], 0);
    assert_eq!(job["report"]["conflicts"], serde_json::json!([]));
    assert_eq!(
        std::fs::read(remote_root.join("notes.txt")).unwrap(),
        b"hello"
    );
    drop(scheduler);
}

// --- named identities and per-vault access ---

fn named_auth(names: &[&str]) -> Auth {
    Auth::Named {
        users: names
            .iter()
            .map(|name| crate::auth::NamedToken {
                name: (*name).to_string(),
                token: format!("{name}-secret").into(),
            })
            .collect(),
    }
}

fn access_grants(grants: &[(&str, &[&str])]) -> crate::config::AccessConfig {
    crate::config::AccessConfig(
        grants
            .iter()
            .map(|(identity, vaults)| {
                (
                    (*identity).to_string(),
                    vaults.iter().map(|vault| (*vault).to_string()).collect(),
                )
            })
            .collect(),
    )
}

fn state_with_access(
    vaults: Vec<Vault>,
    auth: Auth,
    access: Option<crate::config::AccessConfig>,
) -> AppState {
    let mut map = HashMap::new();
    for vault in vaults {
        map.insert(vault.get_name().clone(), vault);
    }
    AppState::from_parts_with_access(map, false, auth, access).unwrap()
}

async fn index_for(base: &str, token: &str) -> Vec<String> {
    reqwest::Client::new()
        .get(format!("{base}{VAULT_PREFIX}"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test]
async fn the_index_only_lists_vaults_granted_to_the_caller() {
    let photos = tempfile::tempdir().unwrap();
    let shared = tempfile::tempdir().unwrap();
    std::fs::write(photos.path().join("a.txt"), b"a").unwrap();
    std::fs::write(shared.path().join("b.txt"), b"b").unwrap();
    let base = spawn(state_with_access(
        vec![
            fs_vault("photos", photos.path().to_path_buf()),
            fs_vault("shared", shared.path().to_path_buf()),
        ],
        named_auth(&["alice", "bob"]),
        Some(access_grants(&[
            ("alice", &["photos"]),
            ("bob", &["photos", "shared"]),
        ])),
    ))
    .await;

    assert_eq!(index_for(&base, "alice-secret").await, ["photos"]);
    assert_eq!(index_for(&base, "bob-secret").await, ["photos", "shared"]);
}

#[tokio::test]
async fn the_jobs_route_only_lists_jobs_for_vaults_granted_to_the_caller() {
    let photos = tempfile::tempdir().unwrap();
    let shared = tempfile::tempdir().unwrap();
    let state = state_with_access(
        vec![
            fs_vault("photos", photos.path().to_path_buf()),
            fs_vault("shared", shared.path().to_path_buf()),
        ],
        named_auth(&["alice", "bob"]),
        Some(access_grants(&[
            ("alice", &["photos"]),
            ("bob", &["photos", "shared"]),
        ])),
    );
    state.jobs().register(JobStatus::new(
        "nightly-photos".to_string(),
        "photos".to_string(),
        crate::config::Direction::Push,
        "0 3 * * *".to_string(),
        false,
        None,
    ));
    state.jobs().register(JobStatus::new(
        "nightly-shared".to_string(),
        "shared".to_string(),
        crate::config::Direction::Pull,
        "0 4 * * *".to_string(),
        false,
        None,
    ));
    let base = spawn(state).await;
    let client = reqwest::Client::new();

    let alice: Vec<serde_json::Value> = client
        .get(format!("{base}/jobs"))
        .bearer_auth("alice-secret")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        alice
            .iter()
            .map(|job| job["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["nightly-photos"],
        "alice is only granted photos"
    );

    let bob: Vec<serde_json::Value> = client
        .get(format!("{base}/jobs"))
        .bearer_auth("bob-secret")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        bob.iter()
            .map(|job| job["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["nightly-photos", "nightly-shared"]
    );
}

#[tokio::test]
async fn a_granted_vault_is_served_to_its_identity() {
    let photos = tempfile::tempdir().unwrap();
    std::fs::write(photos.path().join("a.txt"), b"a").unwrap();
    let base = spawn(state_with_access(
        vec![fs_vault("photos", photos.path().to_path_buf())],
        named_auth(&["alice"]),
        Some(access_grants(&[("alice", &["photos"])])),
    ))
    .await;

    let response = reqwest::Client::new()
        .get(format!("{base}{VAULT_PREFIX}/photos/list"))
        .bearer_auth("alice-secret")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
}

#[tokio::test]
async fn an_ungranted_vault_is_forbidden_with_a_plain_error() {
    let photos = tempfile::tempdir().unwrap();
    let shared = tempfile::tempdir().unwrap();
    std::fs::write(shared.path().join("b.txt"), b"b").unwrap();
    let base = spawn(state_with_access(
        vec![
            fs_vault("photos", photos.path().to_path_buf()),
            fs_vault("shared", shared.path().to_path_buf()),
        ],
        named_auth(&["alice"]),
        Some(access_grants(&[("alice", &["photos"])])),
    ))
    .await;
    let client = reqwest::Client::new();

    for (method, url) in [
        (
            reqwest::Method::GET,
            format!("{base}{VAULT_PREFIX}/shared/list"),
        ),
        (
            reqwest::Method::GET,
            format!("{base}{VAULT_PREFIX}/shared/fetch/b.txt"),
        ),
        (
            reqwest::Method::DELETE,
            format!("{base}{VAULT_PREFIX}/shared/delete/b.txt"),
        ),
    ] {
        let response = client
            .request(method, &url)
            .bearer_auth("alice-secret")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 403, "{url}");
        let body: serde_json::Value = response.json().await.unwrap();
        assert_eq!(body["error"], "you don't have access to vault 'shared'");
    }
    assert!(shared.path().join("b.txt").exists(), "nothing was deleted");
}

#[tokio::test]
async fn an_identity_missing_from_the_access_list_sees_no_vaults() {
    let photos = tempfile::tempdir().unwrap();
    let base = spawn(state_with_access(
        vec![fs_vault("photos", photos.path().to_path_buf())],
        named_auth(&["alice", "charlie"]),
        Some(access_grants(&[("alice", &["photos"])])),
    ))
    .await;

    assert!(index_for(&base, "charlie-secret").await.is_empty());
    let response = reqwest::Client::new()
        .get(format!("{base}{VAULT_PREFIX}/photos/list"))
        .bearer_auth("charlie-secret")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
}

#[tokio::test]
async fn without_an_access_list_named_users_keep_access_to_every_vault() {
    let photos = tempfile::tempdir().unwrap();
    let shared = tempfile::tempdir().unwrap();
    let base = spawn(state_with_access(
        vec![
            fs_vault("photos", photos.path().to_path_buf()),
            fs_vault("shared", shared.path().to_path_buf()),
        ],
        named_auth(&["alice"]),
        None,
    ))
    .await;

    assert_eq!(index_for(&base, "alice-secret").await, ["photos", "shared"]);
    let response = reqwest::Client::new()
        .get(format!("{base}{VAULT_PREFIX}/shared/list"))
        .bearer_auth("alice-secret")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
}

#[tokio::test]
async fn the_anonymous_identity_can_be_granted_vaults_when_auth_is_open() {
    let photos = tempfile::tempdir().unwrap();
    let shared = tempfile::tempdir().unwrap();
    let base = spawn(state_with_access(
        vec![
            fs_vault("photos", photos.path().to_path_buf()),
            fs_vault("shared", shared.path().to_path_buf()),
        ],
        Auth::None,
        Some(access_grants(&[("anonymous", &["photos"])])),
    ))
    .await;

    let names: Vec<String> = reqwest::get(format!("{base}{VAULT_PREFIX}"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(names, ["photos"]);

    let response = reqwest::get(format!("{base}{VAULT_PREFIX}/shared/list"))
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
}

// --- content hashes ---

/// Wraps a real fs origin and records the `content_hash` metadata passed to each `send`, so a
/// test can verify what the daemon handler applied or cleared.
struct RecordingHashOrigin {
    inner: OriginFileSystem,
    sent_hashes: Arc<std::sync::Mutex<Vec<Option<String>>>>,
}

#[async_trait::async_trait]
impl Origin for RecordingHashOrigin {
    async fn fetch(
        &self,
        id: &ObjectId,
    ) -> nimbus_vault::VaultResult<nimbus_vault::origin::ByteStream> {
        self.inner.fetch(id).await
    }
    async fn list(&self, id: &ObjectId) -> nimbus_vault::VaultResult<Vec<Object>> {
        self.inner.list(id).await
    }
    async fn get(&self, id: &ObjectId) -> nimbus_vault::VaultResult<Object> {
        self.inner.get(id).await
    }
    async fn put(
        &self,
        object: &mut Object,
        destination: &ObjectId,
    ) -> nimbus_vault::VaultResult<Object> {
        self.inner.put(object, destination).await
    }
    async fn send(
        &self,
        object: &Object,
        payload: nimbus_vault::origin::ByteStream,
    ) -> nimbus_vault::VaultResult<()> {
        self.sent_hashes
            .lock()
            .unwrap()
            .push(object.get_meta().and_then(|meta| meta.content_hash));
        self.inner.send(object, payload).await
    }
    async fn delete(&self, id: &ObjectId) -> nimbus_vault::VaultResult<()> {
        self.inner.delete(id).await
    }
}

#[test]
fn a_malformed_content_hash_header_is_a_bad_request() {
    let mut headers = HeaderMap::new();
    headers.insert(
        nimbus_vault::CONTENT_HASH_HEADER,
        "not-a-sha256".parse().unwrap(),
    );
    match content_hash_header(&headers) {
        Err(ApiError::BadRequest(reason)) => {
            assert!(
                reason.contains(nimbus_vault::CONTENT_HASH_HEADER),
                "{reason}"
            )
        }
        other => panic!("expected BadRequest, got {other:?}"),
    }
}

#[test]
fn a_valid_or_absent_content_hash_header_parses_and_normalizes() {
    assert!(matches!(content_hash_header(&HeaderMap::new()), Ok(None)));
    let sha = "ab".repeat(32);
    let mut headers = HeaderMap::new();
    headers.insert(
        nimbus_vault::CONTENT_HASH_HEADER,
        sha.to_ascii_uppercase().parse().unwrap(),
    );
    assert_eq!(
        content_hash_header(&headers).unwrap().as_deref(),
        Some(sha.as_str())
    );
}

#[tokio::test]
async fn send_with_a_malformed_content_hash_header_is_a_400_and_keeps_the_file() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), b"keep").unwrap();
    let base = spawn(state_for(
        fs_vault("v", dir.path().to_path_buf()),
        false,
        Auth::None,
    ))
    .await;
    let response = reqwest::Client::new()
        .put(format!("{base}{VAULT_PREFIX}/v/send/a.txt"))
        .header(nimbus_vault::CONTENT_HASH_HEADER, "nope")
        .body("new")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
    assert_eq!(std::fs::read(dir.path().join("a.txt")).unwrap(), b"keep");
}

#[tokio::test]
async fn send_clears_a_stale_hash_without_the_header_and_applies_a_valid_one() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), b"keep").unwrap();
    let sent_hashes = Arc::new(std::sync::Mutex::new(Vec::new()));
    let origin = RecordingHashOrigin {
        inner: OriginFileSystem::new(dir.path().to_path_buf()),
        sent_hashes: sent_hashes.clone(),
    };
    let vault = Vault::from_parts("v".to_string(), Arc::new(origin), ObjectId::from("")).unwrap();
    let base = spawn(state_for(vault, false, Auth::None)).await;
    let client = reqwest::Client::new();
    let url = format!("{base}{VAULT_PREFIX}/v/send/a.txt");

    // The fetched object carries the old hash from fs, but a send without the header clears it.
    let response = client.put(&url).body("next").send().await.unwrap();
    assert_eq!(response.status(), 200);

    let new_hash = nimbus_vault::content_hash::sha256_hex(b"later");
    let response = client
        .put(&url)
        .header(
            nimbus_vault::CONTENT_HASH_HEADER,
            new_hash.to_ascii_uppercase(),
        )
        .body("later")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);

    let seen = sent_hashes.lock().unwrap().clone();
    assert_eq!(seen, vec![None, Some(new_hash)]);
}

#[tokio::test]
async fn http_push_round_trips_content_hash_and_is_idempotent() {
    let local_dir = tempfile::tempdir().unwrap();
    let served_dir = tempfile::tempdir().unwrap();
    std::fs::write(local_dir.path().join("notes.txt"), b"hello").unwrap();
    let base = spawn(state_for(
        fs_vault("v", served_dir.path().to_path_buf()),
        false,
        Auth::None,
    ))
    .await;
    let remote = origin_for(&base, "v");
    let local = fs_vault("local", local_dir.path().to_path_buf());
    let root = ObjectId::from("");

    local.push(&root, &remote).await.unwrap();
    let expected = nimbus_vault::content_hash::sha256_hex(b"hello");
    let got = remote.get(&ObjectId::from("notes.txt")).await.unwrap();
    assert_eq!(
        got.get_meta().unwrap().content_hash.as_deref(),
        Some(expected.as_str())
    );
    let second = local.push(&root, &remote).await.unwrap();
    assert!(second.copied.is_empty(), "{second:?}");
    assert_eq!(second.unchanged, 1);
    assert!(second.conflicts.is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn daemon_sync_uses_content_hash_for_mtime_only_and_same_size_same_mtime_changes() {
    let local_dir = tempfile::tempdir().unwrap();
    let served_dir = tempfile::tempdir().unwrap();
    let local_path = local_dir.path().join("a.txt");
    std::fs::write(&local_path, b"aaaa").unwrap();
    let base = spawn(state_for(
        fs_vault("v", served_dir.path().to_path_buf()),
        false,
        Auth::None,
    ))
    .await;
    let remote = origin_for(&base, "v");
    let local = fs_vault("local", local_dir.path().to_path_buf());
    let root = ObjectId::from("");

    let first = local.push(&root, &remote).await.unwrap();
    assert_eq!(first.copied.len(), 1);
    let original_mtime = std::fs::metadata(&local_path).unwrap().modified().unwrap();

    // Same content, newer mtime: equal content hashes make it unchanged, no conflict/copy.
    std::fs::OpenOptions::new()
        .write(true)
        .open(&local_path)
        .unwrap()
        .set_modified(original_mtime + std::time::Duration::from_secs(60))
        .unwrap();
    let second = local.push(&root, &remote).await.unwrap();
    assert!(second.copied.is_empty(), "{second:?}");
    assert_eq!(second.unchanged, 1);
    assert!(second.conflicts.is_empty());

    // Same size and restored mtime with different bytes: the hash differs, so it is copied.
    std::fs::write(&local_path, b"bbbb").unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&local_path)
        .unwrap()
        .set_modified(original_mtime)
        .unwrap();
    let third = local.push(&root, &remote).await.unwrap();
    assert_eq!(third.copied.len(), 1, "{third:?}");
    assert!(third.copied[0].as_str().ends_with("a.txt"), "{third:?}");
    assert_eq!(
        std::fs::read(served_dir.path().join("a.txt")).unwrap(),
        b"bbbb"
    );
}
