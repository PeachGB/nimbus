use super::*;
use futures::{StreamExt, stream};
use nimbus_vault::{
    VaultResult,
    config::VaultConfig,
    error::VaultError,
    object::{Metadata, Object, ObjectId, validate_name},
    origin::{ByteStream, Origin, StorageLocation, fs::OriginFileSystem},
    vault::Vault,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, Mutex},
};

fn fixture() -> (App, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("files");
    std::fs::create_dir(&root).unwrap();
    let config = dir.path().join("test.toml");
    VaultConfig::new(
        "test".into(),
        ObjectId::default(),
        OriginConfig::Fs { root },
    )
    .save_new(&config)
    .unwrap();
    let mut app = App::with_session_file(dir.path().join("session.toml"));
    app.register_vault(config).unwrap();
    (app, dir)
}

#[tokio::test]
async fn an_exact_target_that_became_a_folder_is_a_conflict() {
    let (mut app, dir) = fixture();
    let root = dir.path().join("files");
    std::fs::write(root.join("notes"), b"draft").unwrap();
    std::fs::create_dir(root.join("target")).unwrap();

    for mode in [TransferMode::Copy, TransferMode::Move] {
        let error = app
            .transfer_to(
                ("test", Path::new("/notes")),
                ("test", Path::new("/"), "target"),
                mode,
                true,
                None,
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("already exists"), "{error}");
        assert!(!root.join("target/notes").exists());
        assert_eq!(std::fs::read(root.join("notes")).unwrap(), b"draft");
    }

    app.cp("test:/notes".into(), "test:/target".into(), None)
        .await
        .unwrap();
    assert_eq!(std::fs::read(root.join("target/notes")).unwrap(), b"draft");
}

#[tokio::test]
async fn an_exact_copy_never_merges_folders_even_when_replacement_is_allowed() {
    let (app, dir) = fixture();
    let root = dir.path().join("files");
    std::fs::create_dir(root.join("first")).unwrap();
    std::fs::create_dir(root.join("second")).unwrap();
    std::fs::write(root.join("first/draft"), b"draft").unwrap();
    let error = app
        .transfer_to(
            ("test", Path::new("/first")),
            ("test", Path::new("/"), "second"),
            TransferMode::Copy,
            true,
            None,
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("directory"), "{error}");
    assert!(!root.join("second/draft").exists());
}

#[tokio::test]
async fn an_exact_move_between_overlapping_vaults_does_not_delete_the_only_copy() {
    let (mut app, dir) = fixture();
    let root = dir.path().join("files");
    let alias = dir.path().join("alias.toml");
    VaultConfig::new(
        "alias".into(),
        ObjectId::default(),
        OriginConfig::Fs { root: root.clone() },
    )
    .save_new(&alias)
    .unwrap();
    app.register_vault(alias).unwrap();
    std::fs::write(root.join("notes.txt"), b"keep").unwrap();
    let error = app
        .transfer_to(
            ("test", Path::new("/notes.txt")),
            ("alias", Path::new("/"), "notes.txt"),
            TransferMode::Move,
            true,
            None,
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("source itself"), "{error}");
    assert_eq!(std::fs::read(root.join("notes.txt")).unwrap(), b"keep");
}

#[tokio::test]
async fn an_exact_copy_checks_the_folder_again_after_taking_the_source_snapshot() {
    let (app, dir) = fixture();
    let root = dir.path().join("files");
    std::fs::create_dir(root.join("source")).unwrap();
    std::fs::write(root.join("source/notes.txt"), b"source content").unwrap();
    let late_folder = root.join("dest");
    let progress = Progress::new({
        let late_folder = late_folder.clone();
        move |event| {
            if matches!(event, TransferEvent::Total { .. }) {
                std::fs::create_dir(&late_folder).unwrap();
                std::fs::write(late_folder.join("keep.txt"), b"their content").unwrap();
            }
        }
    });

    let error = app
        .transfer_to(
            ("test", Path::new("/source")),
            ("test", Path::new("/"), "dest"),
            TransferMode::Copy,
            true,
            Some(&progress),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("already exists"), "{error}");
    assert!(!late_folder.join("notes.txt").exists());
    assert_eq!(
        std::fs::read(late_folder.join("keep.txt")).unwrap(),
        b"their content"
    );
}

#[tokio::test]
async fn an_exact_replacement_can_land_at_a_name_that_has_become_free() {
    let (app, dir) = fixture();
    let root = dir.path().join("files");
    std::fs::write(root.join("first.txt"), b"source").unwrap();
    std::fs::write(root.join("second.txt"), b"destination").unwrap();
    std::fs::remove_file(root.join("second.txt")).unwrap();
    app.transfer_to(
        ("test", Path::new("/first.txt")),
        ("test", Path::new("/"), "second.txt"),
        TransferMode::Copy,
        true,
        None,
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read(root.join("second.txt")).unwrap(), b"source");
}

fn leaf(id: &str, name: &str) -> Object {
    Object::Leaf {
        name: name.into(),
        id: id.into(),
        meta: Metadata::new(),
    }
}

#[test]
fn folded_placement_matching_ignores_the_rename_source_but_not_a_sibling() {
    let source = leaf("notes.txt", "notes.txt");
    let sibling = leaf("NOTES.TXT", "NOTES.TXT");
    let source_id = source.get_id();

    let only_source = vec![source];
    assert_eq!(
        placement_matches(&only_source, "Notes.txt", false, None).len(),
        0
    );
    assert_eq!(
        placement_matches(&only_source, "Notes.txt", true, None).len(),
        1
    );
    assert!(
        placement_matches(&only_source, "Notes.txt", true, Some(&source_id)).is_empty(),
        "a case-only rename must not clash with its own source"
    );

    let with_sibling = vec![leaf("notes.txt", "notes.txt"), sibling];
    let matches = placement_matches(&with_sibling, "Notes.txt", true, Some(&source_id));
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].get_name(), "NOTES.TXT");

    // An exact sibling still clashes when case folding is off.
    let exact = vec![
        leaf("notes.txt", "notes.txt"),
        leaf("Notes.txt", "Notes.txt"),
    ];
    let matches = placement_matches(&exact, "Notes.txt", false, Some(&source_id));
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].get_name(), "Notes.txt");
}
#[tokio::test]
async fn a_move_and_copy_through_overlapping_vault_aliases_refuse_a_destination_inside_the_source()
{
    let (mut app, dir) = fixture();
    let root = dir.path().join("files");
    let inner_root = root.join("docs");
    std::fs::create_dir(&inner_root).unwrap();
    std::fs::write(inner_root.join("notes.txt"), b"keep").unwrap();
    let inner_cfg = dir.path().join("inner.toml");
    VaultConfig::new(
        "inner".into(),
        ObjectId::default(),
        OriginConfig::Fs {
            root: inner_root.clone(),
        },
    )
    .save_new(&inner_cfg)
    .unwrap();
    app.register_vault(inner_cfg).unwrap();

    for move_source in [false, true] {
        let result = if move_source {
            app.mv("test:/docs".into(), "inner:/copy".into(), None)
                .await
        } else {
            app.cp("test:/docs".into(), "inner:/copy".into(), None)
                .await
        };
        let error = result.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("source itself or a location inside it"),
            "{error}"
        );
        assert_eq!(
            std::fs::read(inner_root.join("notes.txt")).unwrap(),
            b"keep"
        );
        assert!(!inner_root.join("copy").exists());
    }

    // A queued plan takes the same path through the handle's job executor.
    let operation = app
        .plan_mv("test:/docs".into(), "inner:/copy".into(), None, false)
        .unwrap();
    let error = match app.handle().execute_job_operation(&operation, None).await {
        Ok(_) => panic!("a move into the source tree must be refused"),
        Err(error) => error,
    };
    assert!(
        error
            .to_string()
            .contains("source itself or a location inside it"),
        "{error}"
    );
    assert_eq!(
        std::fs::read(inner_root.join("notes.txt")).unwrap(),
        b"keep"
    );
}

#[tokio::test]
async fn a_forced_move_between_two_vaults_for_one_folder_refuses_the_same_file() {
    let (mut app, dir) = fixture();
    let root = dir.path().join("files");
    std::fs::write(root.join("notes.txt"), b"keep").unwrap();
    let alias = dir.path().join("alias.toml");
    VaultConfig::new(
        "alias".into(),
        ObjectId::default(),
        OriginConfig::Fs { root: root.clone() },
    )
    .save_new(&alias)
    .unwrap();
    app.register_vault(alias).unwrap();

    let error = app
        .mv_with(
            "test:/notes.txt".into(),
            "alias:/notes.txt".into(),
            None,
            true,
        )
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("source itself or a location inside it"),
        "{error}"
    );
    assert_eq!(std::fs::read(root.join("notes.txt")).unwrap(), b"keep");
}

/// An fs origin that creates a competing file at the rename destination just before the
/// native move runs, to exercise the window after placement checks.
struct RacingOrigin {
    inner: OriginFileSystem,
    root: PathBuf,
}

impl RacingOrigin {
    async fn race(&self, parent: &ObjectId, name: &str) {
        let relative = parent.as_str().trim_matches('/');
        let dir = match relative.is_empty() {
            true => self.root.clone(),
            false => self.root.join(relative),
        };
        let dest = dir.join(name);
        if !dest.exists() {
            std::fs::write(dest, b"other").unwrap();
        }
    }
}

#[async_trait::async_trait]
impl Origin for RacingOrigin {
    async fn fetch(&self, id: &ObjectId) -> VaultResult<ByteStream> {
        self.inner.fetch(id).await
    }
    async fn list(&self, id: &ObjectId) -> VaultResult<Vec<Object>> {
        self.inner.list(id).await
    }
    async fn get(&self, id: &ObjectId) -> VaultResult<Object> {
        self.inner.get(id).await
    }
    async fn put(&self, object: &mut Object, destination: &ObjectId) -> VaultResult<Object> {
        self.inner.put(object, destination).await
    }
    async fn send(&self, object: &Object, payload: ByteStream) -> VaultResult<()> {
        self.inner.send(object, payload).await
    }
    async fn delete(&self, id: &ObjectId) -> VaultResult<()> {
        self.inner.delete(id).await
    }
    async fn local_path(&self, id: &ObjectId, follow_final: bool) -> VaultResult<Option<PathBuf>> {
        self.inner.local_path(id, follow_final).await
    }
    async fn rename(
        &self,
        id: &ObjectId,
        new_parent: &ObjectId,
        new_name: &str,
    ) -> VaultResult<Object> {
        self.race(new_parent, new_name).await;
        self.inner.rename(id, new_parent, new_name).await
    }
    async fn rename_no_replace(
        &self,
        id: &ObjectId,
        new_parent: &ObjectId,
        new_name: &str,
    ) -> VaultResult<Object> {
        self.race(new_parent, new_name).await;
        self.inner.rename_no_replace(id, new_parent, new_name).await
    }
}

fn racing_app(root: &Path, dir: &Path) -> App {
    let vault = Vault::from_parts(
        "test".into(),
        Arc::new(RacingOrigin {
            inner: OriginFileSystem::new(root.to_path_buf()),
            root: root.to_path_buf(),
        }),
        ObjectId::default(),
    )
    .unwrap();
    App::with_vaults(dir.join("session.toml"), [vault]).unwrap()
}

#[tokio::test]
async fn an_exact_move_that_races_a_new_destination_does_not_overwrite_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("files");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("a.txt"), b"source").unwrap();
    let app = racing_app(&root, dir.path());

    let error = app
        .transfer_to(
            ("test", Path::new("/a.txt")),
            ("test", Path::new("/"), "b.txt"),
            TransferMode::Move,
            false,
            None,
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("already exists"), "{error}");
    assert_eq!(std::fs::read(root.join("b.txt")).unwrap(), b"other");
    assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"source");
}

#[tokio::test]
async fn a_plain_move_that_races_a_new_destination_does_not_overwrite_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("files");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("a.txt"), b"source").unwrap();
    let mut app = racing_app(&root, dir.path());

    let error = app
        .mv("test:/a.txt".into(), "test:/b.txt".into(), None)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("already exists"), "{error}");
    assert_eq!(std::fs::read(root.join("b.txt")).unwrap(), b"other");
    assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"source");
}

#[cfg(unix)]
#[test]
fn the_alias_helper_recognizes_an_entry_through_a_parent_alias_but_not_a_hard_link() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    std::fs::create_dir(&real).unwrap();
    std::fs::write(real.join("a.txt"), b"a").unwrap();
    std::fs::hard_link(real.join("a.txt"), real.join("b.txt")).unwrap();
    let alias = dir.path().join("alias");
    std::os::unix::fs::symlink(&real, &alias).unwrap();

    let from = real.join("a.txt");
    let to = alias.join("a.txt");
    assert!(
        destination_aliases_source(&from, &to, &alias).unwrap(),
        "the same entry through a parent symlink is an alias"
    );
    let hard_link = real.join("b.txt");
    assert!(
        !destination_aliases_source(&from, &hard_link, &real).unwrap(),
        "a distinct hard-link directory entry is not the same entry"
    );
}

#[cfg(any(target_os = "macos", windows))]
#[tokio::test]
async fn a_case_only_destination_alias_never_deletes_the_source() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("files");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("notes.txt"), b"keep").unwrap();
    let mut app = App::with_vaults(
        dir.path().join("session.toml"),
        [
            Vault::from_parts(
                "test".into(),
                Arc::new(OriginFileSystem::new(root.clone())),
                ObjectId::default(),
            )
            .unwrap(),
            Vault::from_parts(
                "alias".into(),
                Arc::new(OriginFileSystem::new(root.clone())),
                ObjectId::default(),
            )
            .unwrap(),
        ],
    )
    .unwrap();
    for force in [false, true] {
        std::fs::write(root.join("notes.txt"), b"keep").unwrap();
        let result = if force {
            app.mv_with(
                "test:/notes.txt".into(),
                "alias:/NOTES.TXT".into(),
                None,
                true,
            )
            .await
        } else {
            app.mv("test:/notes.txt".into(), "alias:/NOTES.TXT".into(), None)
                .await
        };
        let error = result.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("source itself or a location inside it"),
            "{error}"
        );
        assert_eq!(std::fs::read(root.join("notes.txt")).unwrap(), b"keep");
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_canonically_equivalent_destination_alias_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("files");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("caf\u{e9}.txt"), b"keep").unwrap();
    let mut app = App::with_vaults(
        dir.path().join("session.toml"),
        [
            Vault::from_parts(
                "test".into(),
                Arc::new(OriginFileSystem::new(root.clone())),
                ObjectId::default(),
            )
            .unwrap(),
            Vault::from_parts(
                "alias".into(),
                Arc::new(OriginFileSystem::new(root.clone())),
                ObjectId::default(),
            )
            .unwrap(),
        ],
    )
    .unwrap();
    let error = app
        .mv(
            "test:/caf\u{e9}.txt".into(),
            "alias:/cafe\u{301}.txt".into(),
            None,
        )
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("source itself or a location inside it"),
        "{error}"
    );
    assert_eq!(std::fs::read(root.join("caf\u{e9}.txt")).unwrap(), b"keep");
}

#[cfg(target_os = "macos")]
#[test]
fn composed_and_decomposed_destination_names_clash_on_macos() {
    assert_eq!(
        super::destination_name_key("CAFÉ.txt"),
        super::destination_name_key("cafe\u{301}.txt"),
    );
}

// --- S3-like prefix storage over one shared key-value store ---

/// One backing bucket shared by several S3-like origins, each scoped to an optional prefix.
/// Keys are full bucket keys; branch markers use the same `.nimbus-dir` suffix as `OriginS3`.
#[derive(Clone, Default)]
struct S3Memory {
    objects: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
}

impl S3Memory {
    fn put_raw(&self, key: &str, bytes: &[u8]) {
        self.objects
            .lock()
            .unwrap()
            .insert(key.to_string(), bytes.to_vec());
    }

    fn snapshot(&self) -> BTreeMap<String, Vec<u8>> {
        self.objects.lock().unwrap().clone()
    }

    fn keys_under(&self, prefix: &str) -> Vec<String> {
        let base = if prefix.is_empty() {
            String::new()
        } else {
            format!("{prefix}/")
        };
        self.objects
            .lock()
            .unwrap()
            .keys()
            .filter(|key| key.starts_with(&base))
            .cloned()
            .collect()
    }
}

struct FakeS3Origin {
    shared: S3Memory,
    prefix: String,
}

impl FakeS3Origin {
    fn new(shared: &S3Memory, prefix: &str) -> Self {
        FakeS3Origin {
            shared: shared.clone(),
            prefix: prefix.trim_matches('/').to_string(),
        }
    }

    fn normalize(id: &ObjectId) -> VaultResult<String> {
        let raw = id.as_str();
        let raw = raw.strip_prefix('/').unwrap_or(raw).trim_end_matches('/');
        if raw.is_empty() {
            return Ok(String::new());
        }
        if raw
            .split('/')
            .any(|segment| segment.is_empty() || matches!(segment, "." | ".."))
        {
            return Err(VaultError::InvalidId(id.to_string()));
        }
        Ok(raw.to_string())
    }

    fn full_key_for(&self, rel: &str) -> String {
        match (self.prefix.is_empty(), rel.is_empty()) {
            (true, true) => String::new(),
            (true, false) => rel.to_string(),
            (false, true) => self.prefix.clone(),
            (false, false) => format!("{}/{rel}", self.prefix),
        }
    }

    fn child_rel(parent: &str, name: &str) -> String {
        if parent.is_empty() {
            name.to_string()
        } else {
            format!("{parent}/{name}")
        }
    }

    fn branch_or_leaf(full: &str, objects: &BTreeMap<String, Vec<u8>>) -> bool {
        let marker = format!("{full}/.nimbus-dir");
        objects.contains_key(&marker)
            || objects
                .keys()
                .any(|key| key.starts_with(&format!("{full}/")))
    }
}

#[async_trait::async_trait]
impl Origin for FakeS3Origin {
    async fn fetch(&self, id: &ObjectId) -> VaultResult<ByteStream> {
        let rel = Self::normalize(id)?;
        let full = self.full_key_for(&rel);
        let bytes = self
            .shared
            .objects
            .lock()
            .unwrap()
            .get(&full)
            .cloned()
            .ok_or_else(|| VaultError::NotFound(id.to_string()))?;
        Ok(Box::pin(stream::once(async move {
            Ok(bytes::Bytes::from(bytes))
        })))
    }

    async fn list(&self, id: &ObjectId) -> VaultResult<Vec<Object>> {
        let rel = Self::normalize(id)?;
        let dir = self.full_key_for(&rel);
        let objects = self.shared.objects.lock().unwrap();
        let base = if dir.is_empty() {
            String::new()
        } else {
            format!("{dir}/")
        };
        if !rel.is_empty() && !objects.keys().any(|key| key.starts_with(&base)) {
            return Err(VaultError::NotFound(id.to_string()));
        }
        let mut branches = BTreeSet::new();
        let mut leaves = Vec::new();
        for (key, bytes) in objects.iter() {
            let Some(rest) = key.strip_prefix(&base) else {
                continue;
            };
            if rest.is_empty() {
                continue;
            }
            if let Some((name, _)) = rest.split_once('/') {
                if name != ".nimbus-dir" {
                    branches.insert(name.to_string());
                }
            } else if rest == ".nimbus-dir" {
                continue;
            } else {
                let child_rel = Self::child_rel(&rel, rest);
                let mut meta = Metadata::new();
                meta.set_size(bytes.len() as u64);
                leaves.push(Object::Leaf {
                    name: rest.to_string(),
                    id: ObjectId::from(child_rel),
                    meta,
                });
            }
        }
        for name in branches {
            let child_rel = Self::child_rel(&rel, &name);
            leaves.push(Object::Branch {
                name,
                id: ObjectId::from(child_rel),
                meta: Metadata::new(),
                children: None,
            });
        }
        Ok(leaves)
    }

    async fn get(&self, id: &ObjectId) -> VaultResult<Object> {
        let rel = Self::normalize(id)?;
        if rel.is_empty() {
            return Ok(Object::root());
        }
        let full = self.full_key_for(&rel);
        let name = rel.rsplit('/').next().unwrap_or(&rel).to_string();
        let objects = self.shared.objects.lock().unwrap();
        let marker = format!("{full}/.nimbus-dir");
        if objects.contains_key(&marker) {
            return Ok(Object::Branch {
                name,
                id: ObjectId::from(rel),
                meta: Metadata::new(),
                children: None,
            });
        }
        if let Some(bytes) = objects.get(&full) {
            let mut meta = Metadata::new();
            meta.set_size(bytes.len() as u64);
            return Ok(Object::Leaf {
                name,
                id: ObjectId::from(rel),
                meta,
            });
        }
        if Self::branch_or_leaf(&full, &objects) {
            return Ok(Object::Branch {
                name,
                id: ObjectId::from(rel),
                meta: Metadata::new(),
                children: None,
            });
        }
        Err(VaultError::NotFound(id.to_string()))
    }

    async fn put(&self, object: &mut Object, destination: &ObjectId) -> VaultResult<Object> {
        let name = object.get_name();
        validate_name(&name)?;
        let parent_rel = Self::normalize(destination)?;
        if matches!(object, Object::Root { .. }) {
            return Err(VaultError::OriginError(
                "Cannot put root object".to_string(),
            ));
        }
        let child_rel = Self::child_rel(&parent_rel, &name);
        let full = self.full_key_for(&child_rel);
        let mut objects = self.shared.objects.lock().unwrap();
        match object {
            Object::Branch { .. } => {
                objects.entry(format!("{full}/.nimbus-dir")).or_default();
                let mut meta = object.get_meta().unwrap_or_default();
                meta.content_hash = None;
                Ok(Object::Branch {
                    name,
                    id: ObjectId::from(child_rel),
                    meta,
                    children: None,
                })
            }
            Object::Leaf { .. } => {
                let bytes = objects.entry(full).or_default();
                let mut meta = Metadata::new();
                meta.set_size(bytes.len() as u64);
                Ok(Object::Leaf {
                    name,
                    id: ObjectId::from(child_rel),
                    meta,
                })
            }
            Object::Root { .. } => unreachable!(),
        }
    }

    async fn send(&self, object: &Object, mut payload: ByteStream) -> VaultResult<()> {
        let rel = Self::normalize(&object.get_id())?;
        let full = self.full_key_for(&rel);
        let mut bytes = Vec::new();
        while let Some(chunk) = payload.next().await {
            bytes.extend_from_slice(&chunk?);
        }
        self.shared.objects.lock().unwrap().insert(full, bytes);
        Ok(())
    }

    async fn storage_location(&self, id: &ObjectId) -> VaultResult<Option<StorageLocation>> {
        let rel = Self::normalize(id)?;
        Ok(Some(StorageLocation {
            store: "memory:fake-bucket".to_string(),
            key: self.full_key_for(&rel),
        }))
    }

    async fn delete(&self, id: &ObjectId) -> VaultResult<()> {
        let rel = Self::normalize(id)?;
        if rel.is_empty() {
            return Err(VaultError::Reserved("the vault root".to_string()));
        }
        let full = self.full_key_for(&rel);
        let mut objects = self.shared.objects.lock().unwrap();
        if Self::branch_or_leaf(&full, &objects) {
            let base = format!("{full}/");
            objects.retain(|key, _| !key.starts_with(&base) && key != &full);
            Ok(())
        } else if objects.remove(&full).is_some() {
            Ok(())
        } else {
            Err(VaultError::NotFound(id.to_string()))
        }
    }
}

fn s3_vault(name: &str, shared: &S3Memory, prefix: &str) -> Vault {
    Vault::from_parts(
        name.to_string(),
        Arc::new(FakeS3Origin::new(shared, prefix)),
        ObjectId::from("/"),
    )
    .unwrap()
}

fn s3_app(shared: &S3Memory, a: &str, b: &str) -> (App, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let app = App::with_vaults(
        dir.path().join("session.toml"),
        [s3_vault("a", shared, a), s3_vault("b", shared, b)],
    )
    .unwrap();
    (app, dir)
}

#[allow(clippy::too_many_arguments)]
async fn transfer_paths(
    app: &App,
    source_vault: &str,
    source: &Path,
    dest_vault: &str,
    dest: &Path,
    delete_source: bool,
    force: bool,
    progress: Option<&Progress>,
) -> Result<()> {
    let handle = app.handle();
    let source_vault = handle.bind(source_vault).unwrap();
    let dest_vault = handle.bind(dest_vault).unwrap();
    handle
        .transfer_paths(
            &source_vault,
            source,
            &dest_vault,
            dest,
            delete_source,
            force,
            progress,
        )
        .await
}

#[tokio::test]
async fn an_exact_s3_alias_through_another_vault_is_refused_without_writing() {
    let shared = S3Memory::default();
    shared.put_raw("docs/report", b"important");
    let (app, _dir) = s3_app(&shared, "", "docs");
    let before = shared.snapshot();

    for mode in [TransferMode::Copy, TransferMode::Move] {
        let error = app
            .transfer_to(
                ("a", Path::new("/docs/report")),
                ("b", Path::new("/"), "report"),
                mode,
                true,
                None,
            )
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("source itself or a location inside it"),
            "{error}"
        );
        assert_eq!(shared.snapshot(), before);
    }
    for delete_source in [false, true] {
        let error = transfer_paths(
            &app,
            "a",
            Path::new("/docs/report"),
            "b",
            Path::new("/report"),
            delete_source,
            true,
            None,
        )
        .await
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("source itself or a location inside it"),
            "{error}"
        );
        assert_eq!(shared.snapshot(), before);
    }
}

#[tokio::test]
async fn an_s3_move_into_a_descendant_of_the_source_is_refused_without_writing() {
    let shared = S3Memory::default();
    shared.put_raw("docs/report", b"important");
    let (app, _dir) = s3_app(&shared, "", "docs");
    let before = shared.snapshot();

    for mode in [TransferMode::Copy, TransferMode::Move] {
        let error = app
            .transfer_to(
                ("a", Path::new("/docs")),
                ("b", Path::new("/"), "archive"),
                mode,
                false,
                None,
            )
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("source itself or a location inside it"),
            "{error}"
        );
        assert_eq!(shared.snapshot(), before);
    }
    for delete_source in [false, true] {
        let error = transfer_paths(
            &app,
            "a",
            Path::new("/docs"),
            "b",
            Path::new("/archive"),
            delete_source,
            false,
            None,
        )
        .await
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("source itself or a location inside it"),
            "{error}"
        );
        assert_eq!(shared.snapshot(), before);
    }
}

#[tokio::test]
async fn an_s3_move_to_an_ancestor_destination_is_refused_and_leaves_the_store_unchanged() {
    // The placement clash check usually catches this case before the overlap guard; the
    // direct guard test below covers the destination-ancestor branch of `check_overlap`.
    let shared = S3Memory::default();
    shared.put_raw("docs/report/report", b"important");
    let (app, _dir) = s3_app(&shared, "", "docs");
    let before = shared.snapshot();

    for mode in [TransferMode::Copy, TransferMode::Move] {
        let error = app
            .transfer_to(
                ("a", Path::new("/docs/report/report")),
                ("b", Path::new("/"), "report"),
                mode,
                false,
                None,
            )
            .await
            .unwrap_err();
        assert!(!error.to_string().is_empty());
        assert_eq!(shared.snapshot(), before);
    }
    for delete_source in [false, true] {
        let error = transfer_paths(
            &app,
            "a",
            Path::new("/docs/report/report"),
            "b",
            Path::new("/"),
            delete_source,
            false,
            None,
        )
        .await
        .unwrap_err();
        assert!(!error.to_string().is_empty());
        assert_eq!(shared.snapshot(), before);
    }
}

#[tokio::test]
async fn the_overlap_guard_refuses_a_destination_that_is_an_ancestor_of_the_source() {
    let shared = S3Memory::default();
    shared.put_raw("docs/report/report", b"important");
    let source = s3_vault("a", &shared, "");
    let dest = s3_vault("b", &shared, "docs");
    let source_id = ObjectId::from("docs/report/report");
    let object = source.get_fresh(source_id.clone()).await.unwrap();
    let parent = dest.get_id();

    let error = App::check_overlap(&source, &object, &dest, &parent, "report")
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("source itself or a location inside it"),
        "{error}"
    );
}

#[test]
fn storage_keys_join_without_a_leading_slash_at_the_root() {
    assert_eq!(join_storage_key("", "report"), "report");
    assert_eq!(join_storage_key("docs", "report"), "docs/report");
}

#[tokio::test]
async fn a_queued_s3_move_through_an_overlapping_prefix_is_refused_without_writing() {
    let shared = S3Memory::default();
    shared.put_raw("docs/report", b"important");
    let (app, _dir) = s3_app(&shared, "", "docs");
    let before = shared.snapshot();
    let operation = app
        .plan_mv("a:/docs".into(), "b:/archive".into(), None, false)
        .unwrap();
    let error = match app.handle().execute_job_operation(&operation, None).await {
        Ok(_) => panic!("a move into an overlapping S3 prefix must be refused"),
        Err(error) => error,
    };
    assert!(
        error
            .to_string()
            .contains("source itself or a location inside it"),
        "{error}"
    );
    assert_eq!(shared.snapshot(), before);
}

#[tokio::test]
async fn an_s3_move_between_disjoint_prefixes_succeeds_and_deletes_only_the_source() {
    for through_paths in [false, true] {
        let shared = S3Memory::default();
        shared.put_raw("docs/report", b"important");
        let (app, _dir) = s3_app(&shared, "docs", "docs2");

        if through_paths {
            transfer_paths(
                &app,
                "a",
                Path::new("/report"),
                "b",
                Path::new("/report"),
                true,
                false,
                None,
            )
            .await
            .unwrap();
        } else {
            app.transfer_to(
                ("a", Path::new("/report")),
                ("b", Path::new("/"), "report"),
                TransferMode::Move,
                false,
                None,
            )
            .await
            .unwrap();
        }

        assert_eq!(shared.keys_under("docs"), Vec::<String>::new());
        let after = shared.snapshot();
        assert_eq!(
            after.get("docs2/report").map(Vec::as_slice),
            Some(b"important".as_slice())
        );
        assert_eq!(after.len(), 1, "{after:?}");
    }
}
