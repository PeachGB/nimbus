use super::*;
use crate::{
    app::App,
    progress::{CancelToken, Cancelled, Progress, TransferEvent},
};
use futures::{StreamExt, stream};
use nimbus_vault::{
    VaultResult,
    error::VaultError,
    object::Metadata,
    origin::{ByteStream, Origin, fs::OriginFileSystem, vault::OriginVault},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{Arc, Mutex},
};

fn fs_vault(name: &str, root: PathBuf) -> Vault {
    let origin = OriginFileSystem::new(root);
    Vault::from_parts(name.to_string(), Arc::new(origin), ObjectId::from("")).unwrap()
}

fn two_vault_app(source_root: &Path, dest_root: &Path) -> App {
    App::with_vaults(
        PathBuf::from("/nonexistent/nimbus-snapshot-tests/session.toml"),
        [
            fs_vault("source", source_root.to_path_buf()),
            fs_vault("dest", dest_root.to_path_buf()),
        ],
    )
    .unwrap()
}

fn folder_tree(root: &Path) {
    std::fs::create_dir_all(root.join("docs/nested")).unwrap();
    std::fs::write(root.join("docs/a.txt"), b"top-level").unwrap();
    std::fs::write(root.join("docs/nested/b.txt"), b"nested").unwrap();
}

/// Two files in `docs`, so a progress callback can edit the first after the second starts.
fn two_file_tree(root: &Path) {
    std::fs::create_dir_all(root.join("docs")).unwrap();
    std::fs::write(root.join("docs/a.txt"), b"original a").unwrap();
    std::fs::write(root.join("docs/b.txt"), b"original b").unwrap();
}

/// An app whose `source` vault is another vault (`OriginVault`) over an fs vault, so the
/// source's metadata passes through a wrapped `Vault` cache.
fn nested_source_app(source_root: &Path, dest_root: &Path) -> App {
    let inner = Arc::new(fs_vault("inner", source_root.to_path_buf()));
    let source = Vault::from_parts(
        "source".to_string(),
        Arc::new(OriginVault::new(inner)),
        ObjectId::from(""),
    )
    .unwrap();
    App::with_vaults(
        PathBuf::from("/nonexistent/nimbus-snapshot-tests/session.toml"),
        [source, fs_vault("dest", dest_root.to_path_buf())],
    )
    .unwrap()
}

/// An fs origin with no native rename, so `rename` takes its copy-then-delete fallback.
struct NoRenameOrigin {
    inner: OriginFileSystem,
}

#[async_trait::async_trait]
impl Origin for NoRenameOrigin {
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
}

/// A destination origin that runs `after_send` once every `send` completes. Tests use it to
/// change the source after the copy has finished but before a move's removal walk starts.
struct AfterSendOrigin {
    inner: OriginFileSystem,
    after_send: Box<dyn Fn() + Send + Sync>,
}

#[async_trait::async_trait]
impl Origin for AfterSendOrigin {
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
        self.inner.send(object, payload).await?;
        (self.after_send)();
        Ok(())
    }

    async fn delete(&self, id: &ObjectId) -> VaultResult<()> {
        self.inner.delete(id).await
    }
}

fn app_with_dest_origin(source_root: &Path, dest_origin: Arc<dyn Origin>) -> App {
    let dest = Vault::from_parts("dest".to_string(), dest_origin, ObjectId::from("")).unwrap();
    App::with_vaults(
        PathBuf::from("/nonexistent/nimbus-snapshot-tests/session.toml"),
        [fs_vault("source", source_root.to_path_buf()), dest],
    )
    .unwrap()
}

/// An origin with no native rename whose `delete` fails for one id with `message`.
struct FailingDeleteOrigin {
    inner: NoRenameOrigin,
    fail_id: ObjectId,
    message: &'static str,
}

#[async_trait::async_trait]
impl Origin for FailingDeleteOrigin {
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
        if id == &self.fail_id {
            return Err(VaultError::OriginError(self.message.to_string()));
        }
        self.inner.delete(id).await
    }
}

/// An in-memory origin keyed like an S3 bucket another tool wrote, so an object `docs` can sit
/// beside keys under `docs/`. It follows `OriginS3` without markers: `get` presents that
/// ambiguous name as a branch, `fetch` and `delete` refuse it, and once its children are gone
/// `list(docs)` is `NotFound` while `get(docs)` returns the leftover file.
struct AmbiguousOrigin {
    files: Mutex<BTreeMap<String, Vec<u8>>>,
}

impl AmbiguousOrigin {
    fn new(files: &[(&str, &str)]) -> Self {
        let files = files
            .iter()
            .map(|(key, contents)| (key.to_string(), contents.as_bytes().to_vec()))
            .collect();
        AmbiguousOrigin {
            files: Mutex::new(files),
        }
    }

    fn has_children(&self, rel: &str) -> bool {
        let prefix = format!("{rel}/");
        let files = self.files.lock().unwrap();
        files.keys().any(|key| key.starts_with(&prefix))
    }

    /// Fails for a name that is both a file and a folder, as `OriginS3` does.
    fn refuse_ambiguous(&self, rel: &str) -> VaultResult<()> {
        if self.file(rel).is_some() && self.has_children(rel) {
            return Err(VaultError::OriginError(format!(
                "'{rel}' is both a file and a folder"
            )));
        }
        Ok(())
    }

    fn file(&self, key: &str) -> Option<Vec<u8>> {
        self.files.lock().unwrap().get(key).cloned()
    }

    fn normalize(id: &ObjectId) -> String {
        id.as_str()
            .trim_start_matches('/')
            .trim_end_matches('/')
            .to_string()
    }

    fn child_rel(parent: &str, name: &str) -> String {
        if parent.is_empty() {
            name.to_string()
        } else {
            format!("{parent}/{name}")
        }
    }

    fn meta(bytes: &[u8]) -> Metadata {
        let mut meta = Metadata::new();
        meta.set_size(bytes.len() as u64);
        meta
    }

    fn branch(name: &str, rel: &str) -> Object {
        Object::Branch {
            name: name.to_string(),
            id: ObjectId::from(rel),
            meta: Metadata::new(),
            children: None,
        }
    }

    fn leaf(name: &str, rel: &str, bytes: &[u8]) -> Object {
        Object::Leaf {
            name: name.to_string(),
            id: ObjectId::from(rel),
            meta: Self::meta(bytes),
        }
    }
}

#[async_trait::async_trait]
impl Origin for AmbiguousOrigin {
    async fn fetch(&self, id: &ObjectId) -> VaultResult<ByteStream> {
        let rel = Self::normalize(id);
        self.refuse_ambiguous(&rel)?;
        let bytes = self
            .file(&rel)
            .ok_or_else(|| VaultError::NotFound(id.to_string()))?;
        Ok(Box::pin(stream::once(async move {
            Ok(bytes::Bytes::from(bytes))
        })))
    }

    async fn list(&self, id: &ObjectId) -> VaultResult<Vec<Object>> {
        let rel = Self::normalize(id);
        let base = if rel.is_empty() {
            String::new()
        } else {
            format!("{rel}/")
        };
        let files = self.files.lock().unwrap();
        let mut branches = BTreeSet::new();
        let mut leaves = Vec::new();
        for (key, bytes) in files.iter() {
            let Some(rest) = key.strip_prefix(&base) else {
                continue;
            };
            if let Some((name, _)) = rest.split_once('/') {
                branches.insert(name.to_string());
            } else {
                leaves.push(Self::leaf(rest, &Self::child_rel(&rel, rest), bytes));
            }
        }
        if !rel.is_empty() && branches.is_empty() && leaves.is_empty() {
            return Err(VaultError::NotFound(id.to_string()));
        }
        let mut children: Vec<_> = branches
            .iter()
            .map(|name| Self::branch(name, &Self::child_rel(&rel, name)))
            .collect();
        children.extend(
            leaves
                .into_iter()
                .filter(|leaf| !branches.contains(&leaf.get_name())),
        );
        Ok(children)
    }

    async fn get(&self, id: &ObjectId) -> VaultResult<Object> {
        let rel = Self::normalize(id);
        if rel.is_empty() {
            return Ok(Object::root());
        }
        let name = rel.rsplit('/').next().unwrap_or(&rel).to_string();
        if self.has_children(&rel) {
            return Ok(Self::branch(&name, &rel));
        }
        match self.file(&rel) {
            Some(bytes) => Ok(Self::leaf(&name, &rel, &bytes)),
            None => Err(VaultError::NotFound(id.to_string())),
        }
    }

    async fn put(&self, object: &mut Object, destination: &ObjectId) -> VaultResult<Object> {
        let parent = Self::normalize(destination);
        let name = object.get_name();
        let rel = Self::child_rel(&parent, &name);
        if matches!(object, Object::Branch { .. }) {
            return Ok(Self::branch(&name, &rel));
        }
        self.files.lock().unwrap().insert(rel.clone(), Vec::new());
        Ok(Self::leaf(&name, &rel, &[]))
    }

    async fn send(&self, object: &Object, mut payload: ByteStream) -> VaultResult<()> {
        let rel = Self::normalize(&object.get_id());
        let mut bytes = Vec::new();
        while let Some(chunk) = payload.next().await {
            bytes.extend_from_slice(&chunk?);
        }
        self.files.lock().unwrap().insert(rel, bytes);
        Ok(())
    }

    async fn delete(&self, id: &ObjectId) -> VaultResult<()> {
        let rel = Self::normalize(id);
        self.refuse_ambiguous(&rel)?;
        let prefix = format!("{rel}/");
        let mut files = self.files.lock().unwrap();
        let before = files.len();
        files.retain(|key, _| *key != rel && !key.starts_with(&prefix));
        if files.len() == before {
            return Err(VaultError::NotFound(id.to_string()));
        }
        Ok(())
    }
}

fn no_rename_origin(root: &Path) -> NoRenameOrigin {
    NoRenameOrigin {
        inner: OriginFileSystem::new(root.to_path_buf()),
    }
}

fn no_rename_app(origin: Arc<dyn Origin>) -> App {
    let vault = Vault::from_parts("v1".to_string(), origin, ObjectId::from("")).unwrap();
    App::with_vaults(
        PathBuf::from("/nonexistent/nimbus-snapshot-tests/session.toml"),
        [vault],
    )
    .unwrap()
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

async fn rename_with_progress(
    app: &App,
    vault: &str,
    source: &Path,
    new_name: &str,
    progress: Option<&Progress>,
) -> Result<()> {
    let handle = app.handle();
    let vault = handle.bind(vault).unwrap();
    handle
        .rename_with_progress(&vault, source, new_name, progress)
        .await
}

#[tokio::test]
async fn a_move_across_vaults_keeps_a_file_added_to_the_source_after_the_snapshot() {
    let source_root = tempfile::tempdir().unwrap();
    let dest_root = tempfile::tempdir().unwrap();
    folder_tree(source_root.path());
    let app = two_vault_app(source_root.path(), dest_root.path());
    let late = source_root.path().join("docs/late.txt");
    let progress = Progress::new({
        let late = late.clone();
        move |event| {
            if matches!(event, TransferEvent::Total { .. }) {
                std::fs::write(&late, b"late").unwrap();
            }
        }
    });

    let error = transfer_paths(
        &app,
        "source",
        Path::new("/docs"),
        "dest",
        Path::new("/"),
        true,
        false,
        Some(&progress),
    )
    .await
    .unwrap_err();

    let message = error.to_string();
    assert!(message.contains("partly removed"), "{message}");
    assert!(message.contains("changed in the source"), "{message}");
    assert!(
        message.contains(&Path::new("docs").join("late.txt").display().to_string()),
        "{message}"
    );
    assert!(message.contains("added"), "{message}");

    // The snapshot files were copied and removed from the source; the late file stayed put.
    assert_eq!(
        std::fs::read(dest_root.path().join("docs/a.txt")).unwrap(),
        b"top-level"
    );
    assert_eq!(
        std::fs::read(dest_root.path().join("docs/nested/b.txt")).unwrap(),
        b"nested"
    );
    assert!(!dest_root.path().join("docs/late.txt").exists());
    assert_eq!(std::fs::read(&late).unwrap(), b"late");
    assert!(!source_root.path().join("docs/a.txt").exists());
    assert!(!source_root.path().join("docs/nested").exists());
    assert!(source_root.path().join("docs").is_dir());
}

#[tokio::test]
async fn a_move_across_vaults_copies_a_source_file_edited_after_the_snapshot() {
    let source_root = tempfile::tempdir().unwrap();
    let dest_root = tempfile::tempdir().unwrap();
    std::fs::create_dir(source_root.path().join("docs")).unwrap();
    std::fs::write(source_root.path().join("docs/notes.txt"), b"before").unwrap();
    std::fs::write(source_root.path().join("docs/other.txt"), b"other").unwrap();
    let app = two_vault_app(source_root.path(), dest_root.path());
    let edited = source_root.path().join("docs/notes.txt");
    let progress = Progress::new({
        let edited = edited.clone();
        move |event| {
            if matches!(event, TransferEvent::Total { .. }) {
                std::fs::write(&edited, b"a much longer edit").unwrap();
            }
        }
    });

    transfer_paths(
        &app,
        "source",
        Path::new("/docs"),
        "dest",
        Path::new("/"),
        true,
        false,
        Some(&progress),
    )
    .await
    .unwrap();

    // The edit landed before the copied file's turn, so its fresh metadata and bytes are
    // copied together and the source needs no leftover: both files and the folder are gone.
    assert!(!source_root.path().join("docs").exists());
    assert_eq!(
        std::fs::read(dest_root.path().join("docs/notes.txt")).unwrap(),
        b"a much longer edit"
    );
    assert_eq!(
        std::fs::read(dest_root.path().join("docs/other.txt")).unwrap(),
        b"other"
    );
}

/// Starts copying two files and edits whichever was copied first when the second file's copy
/// starts, then returns the progress and a handle to the edited file's name. The edit changes
/// the size, so it is observable even without timestamps (which the filesystem may have a coarse
/// resolution for).
fn edit_first_file_when_second_copy_starts(
    docs: PathBuf,
) -> (Progress, Arc<std::sync::Mutex<Option<String>>>) {
    let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let edited = Arc::new(std::sync::Mutex::new(None::<String>));
    let progress = Progress::new({
        let seen = seen.clone();
        let edited = edited.clone();
        move |event| {
            let TransferEvent::File { path, .. } = event else {
                return;
            };
            let Some(name) = path
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_string)
            else {
                return;
            };
            let mut seen = seen.lock().unwrap();
            if seen.len() == 1 {
                let first = seen[0].clone();
                std::fs::write(docs.join(&first), b"a much longer edit made after the copy")
                    .unwrap();
                *edited.lock().unwrap() = Some(first);
            }
            if !seen.contains(&name) {
                seen.push(name);
            }
        }
    });
    (progress, edited)
}

async fn assert_edit_after_copy_is_kept(app: App, source_root: &Path, dest_root: &Path) {
    let (progress, edited) = edit_first_file_when_second_copy_starts(source_root.join("docs"));
    let error = transfer_paths(
        &app,
        "source",
        Path::new("/docs"),
        "dest",
        Path::new("/"),
        true,
        false,
        Some(&progress),
    )
    .await
    .unwrap_err();

    let edited = edited
        .lock()
        .unwrap()
        .clone()
        .expect("the second file event must edit the first file");
    let other = if edited == "a.txt" { "b.txt" } else { "a.txt" };
    let edited_path = source_root.join("docs").join(&edited);
    let original_edited: &[u8] = if edited == "a.txt" {
        b"original a"
    } else {
        b"original b"
    };
    let original_other: &[u8] = if other == "a.txt" {
        b"original a"
    } else {
        b"original b"
    };

    let message = error.to_string();
    assert!(message.contains("partly removed"), "{message}");
    assert!(message.contains("changed"), "{message}");
    assert!(
        message.contains(&Path::new("docs").join(&edited).display().to_string()),
        "{message}"
    );

    // The edit made after the copy stayed in the source and was reported; the untouched file
    // was removed. The destination holds what was copied before the edit.
    assert_eq!(
        std::fs::read(&edited_path).unwrap(),
        b"a much longer edit made after the copy"
    );
    assert!(!source_root.join("docs").join(other).exists());
    assert_eq!(
        std::fs::read(dest_root.join("docs").join(&edited)).unwrap(),
        original_edited
    );
    assert_eq!(
        std::fs::read(dest_root.join("docs").join(other)).unwrap(),
        original_other
    );
}

#[tokio::test]
async fn editing_a_file_after_it_was_copied_keeps_the_edit_in_an_fs_source() {
    let source_root = tempfile::tempdir().unwrap();
    let dest_root = tempfile::tempdir().unwrap();
    two_file_tree(source_root.path());
    let app = two_vault_app(source_root.path(), dest_root.path());

    assert_edit_after_copy_is_kept(app, source_root.path(), dest_root.path()).await;
}

#[tokio::test]
async fn editing_a_file_after_it_was_copied_keeps_the_edit_in_a_nested_vault_source() {
    let source_root = tempfile::tempdir().unwrap();
    let dest_root = tempfile::tempdir().unwrap();
    two_file_tree(source_root.path());
    let app = nested_source_app(source_root.path(), dest_root.path());

    assert_edit_after_copy_is_kept(app, source_root.path(), dest_root.path()).await;
}

#[tokio::test]
async fn a_branch_replaced_by_a_file_during_a_move_is_kept_and_reported() {
    let source_root = tempfile::tempdir().unwrap();
    let dest_root = tempfile::tempdir().unwrap();
    std::fs::create_dir(source_root.path().join("docs")).unwrap();
    std::fs::write(source_root.path().join("docs/a.txt"), b"top-level").unwrap();
    let docs = source_root.path().join("docs");
    let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let app = app_with_dest_origin(
        source_root.path(),
        Arc::new(AfterSendOrigin {
            inner: OriginFileSystem::new(dest_root.path().to_path_buf()),
            after_send: {
                let docs = docs.clone();
                Box::new(move || {
                    if !ran.swap(true, std::sync::atomic::Ordering::SeqCst) {
                        std::fs::remove_dir_all(&docs).unwrap();
                        std::fs::write(&docs, b"replaced by a file").unwrap();
                    }
                })
            },
        }),
    );

    let error = transfer_paths(
        &app,
        "source",
        Path::new("/docs"),
        "dest",
        Path::new("/"),
        true,
        false,
        None,
    )
    .await
    .unwrap_err();

    let message = error.to_string();
    assert!(message.contains("partly removed"), "{message}");
    assert!(message.contains("changed"), "{message}");
    assert!(message.contains("docs"), "{message}");

    assert!(docs.is_file());
    assert_eq!(std::fs::read(&docs).unwrap(), b"replaced by a file");
    // The copy itself still placed the snapshotted folder.
    assert_eq!(
        std::fs::read(dest_root.path().join("docs/a.txt")).unwrap(),
        b"top-level"
    );
}

#[tokio::test]
async fn a_leaf_replaced_by_a_folder_during_a_move_is_kept_and_reported() {
    let source_root = tempfile::tempdir().unwrap();
    let dest_root = tempfile::tempdir().unwrap();
    let file = source_root.path().join("file.txt");
    std::fs::write(&file, b"original file").unwrap();
    let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let app = app_with_dest_origin(
        source_root.path(),
        Arc::new(AfterSendOrigin {
            inner: OriginFileSystem::new(dest_root.path().to_path_buf()),
            after_send: {
                let file = file.clone();
                Box::new(move || {
                    if !ran.swap(true, std::sync::atomic::Ordering::SeqCst) {
                        std::fs::remove_file(&file).unwrap();
                        std::fs::create_dir(&file).unwrap();
                        std::fs::write(file.join("inside.txt"), b"now a folder").unwrap();
                    }
                })
            },
        }),
    );

    let error = transfer_paths(
        &app,
        "source",
        Path::new("/file.txt"),
        "dest",
        Path::new("/"),
        true,
        false,
        None,
    )
    .await
    .unwrap_err();

    let message = error.to_string();
    assert!(message.contains("partly removed"), "{message}");
    assert!(message.contains("changed"), "{message}");
    assert!(message.contains("file.txt"), "{message}");

    assert!(file.is_dir());
    assert_eq!(
        std::fs::read(file.join("inside.txt")).unwrap(),
        b"now a folder"
    );
    assert_eq!(
        std::fs::read(dest_root.path().join("file.txt")).unwrap(),
        b"original file"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn moving_a_folder_with_an_in_root_symlinked_folder_removes_only_the_link() {
    let source_root = tempfile::tempdir().unwrap();
    let dest_root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(source_root.path().join("docs")).unwrap();
    std::fs::create_dir_all(source_root.path().join("keep")).unwrap();
    std::fs::write(source_root.path().join("keep/precious.txt"), b"precious").unwrap();
    std::os::unix::fs::symlink("../keep", source_root.path().join("docs/link")).unwrap();
    let app = two_vault_app(source_root.path(), dest_root.path());

    transfer_paths(
        &app,
        "source",
        Path::new("/docs"),
        "dest",
        Path::new("/"),
        true,
        false,
        None,
    )
    .await
    .unwrap();

    // Removing the moved folder unlinked the link itself; its target, outside the moved tree,
    // was never touched.
    assert_eq!(
        std::fs::read(source_root.path().join("keep/precious.txt")).unwrap(),
        b"precious"
    );
    assert!(!source_root.path().join("docs").exists());
    assert_eq!(
        std::fs::read(dest_root.path().join("docs/link/precious.txt")).unwrap(),
        b"precious"
    );
}

#[tokio::test]
async fn cancelling_after_the_snapshot_keeps_the_source_and_removes_the_new_destination() {
    let source_root = tempfile::tempdir().unwrap();
    let dest_root = tempfile::tempdir().unwrap();
    folder_tree(source_root.path());
    let app = two_vault_app(source_root.path(), dest_root.path());
    let token = CancelToken::new();
    let progress = Progress::new({
        let token = token.clone();
        move |event| {
            if matches!(event, TransferEvent::Total { .. }) {
                token.cancel();
            }
        }
    })
    .with_cancel(token.clone());

    let error = transfer_paths(
        &app,
        "source",
        Path::new("/docs"),
        "dest",
        Path::new("/"),
        true,
        false,
        Some(&progress),
    )
    .await
    .unwrap_err();

    assert!(token.is_cancelled());
    assert!(error.downcast_ref::<Cancelled>().is_some(), "{error}");
    assert_eq!(
        std::fs::read(source_root.path().join("docs/a.txt")).unwrap(),
        b"top-level"
    );
    assert_eq!(
        std::fs::read(source_root.path().join("docs/nested/b.txt")).unwrap(),
        b"nested"
    );
    assert!(!dest_root.path().join("docs").exists());
    assert!(
        std::fs::read_dir(dest_root.path())
            .unwrap()
            .next()
            .is_none(),
        "cancellation left a partial destination"
    );
}

#[tokio::test]
async fn an_unchanged_move_across_vaults_removes_the_whole_source() {
    let source_root = tempfile::tempdir().unwrap();
    let dest_root = tempfile::tempdir().unwrap();
    folder_tree(source_root.path());
    let app = two_vault_app(source_root.path(), dest_root.path());
    let progress = Progress::new(|_| {});

    transfer_paths(
        &app,
        "source",
        Path::new("/docs"),
        "dest",
        Path::new("/"),
        true,
        false,
        Some(&progress),
    )
    .await
    .unwrap();

    assert!(!source_root.path().join("docs").exists());
    assert!(
        std::fs::read_dir(source_root.path())
            .unwrap()
            .next()
            .is_none(),
        "the moved source folder was not fully removed"
    );
    assert_eq!(
        std::fs::read(dest_root.path().join("docs/a.txt")).unwrap(),
        b"top-level"
    );
    assert_eq!(
        std::fs::read(dest_root.path().join("docs/nested/b.txt")).unwrap(),
        b"nested"
    );
}

#[tokio::test]
async fn a_rename_fallback_keeps_a_file_added_after_the_snapshot_under_the_old_name() {
    let root = tempfile::tempdir().unwrap();
    folder_tree(root.path());
    let app = no_rename_app(Arc::new(no_rename_origin(root.path())));
    let late = root.path().join("docs/late.txt");
    let progress = Progress::new({
        let late = late.clone();
        move |event| {
            if matches!(event, TransferEvent::Total { .. }) {
                std::fs::write(&late, b"late").unwrap();
            }
        }
    });

    let error = rename_with_progress(&app, "v1", Path::new("/docs"), "papers", Some(&progress))
        .await
        .unwrap_err();

    let message = error.to_string();
    assert!(message.contains("renamed copy"), "{message}");
    assert!(message.contains("kept under the old name"), "{message}");
    assert!(message.contains("late.txt"), "{message}");
    assert!(message.contains("added"), "{message}");

    assert_eq!(
        std::fs::read(root.path().join("papers/a.txt")).unwrap(),
        b"top-level"
    );
    assert_eq!(
        std::fs::read(root.path().join("papers/nested/b.txt")).unwrap(),
        b"nested"
    );
    assert!(!root.path().join("papers/late.txt").exists());
    assert_eq!(std::fs::read(&late).unwrap(), b"late");
    assert!(!root.path().join("docs/a.txt").exists());
    assert!(!root.path().join("docs/nested").exists());
    assert!(root.path().join("docs").is_dir());
}

#[tokio::test]
async fn an_unchanged_rename_fallback_still_removes_the_old_name() {
    let root = tempfile::tempdir().unwrap();
    folder_tree(root.path());
    let app = no_rename_app(Arc::new(no_rename_origin(root.path())));

    rename_with_progress(&app, "v1", Path::new("/docs"), "papers", None)
        .await
        .unwrap();

    assert!(!root.path().join("docs").exists());
    assert_eq!(
        std::fs::read(root.path().join("papers/a.txt")).unwrap(),
        b"top-level"
    );
    assert_eq!(
        std::fs::read(root.path().join("papers/nested/b.txt")).unwrap(),
        b"nested"
    );
}

#[tokio::test]
async fn a_rename_keeps_the_copy_when_deleting_the_original_file_fails() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("note.txt"), b"file contents").unwrap();
    let app = no_rename_app(Arc::new(FailingDeleteOrigin {
        inner: no_rename_origin(root.path()),
        fail_id: ObjectId::from("note.txt"),
        message: "storage timed out",
    }));

    let error = rename_with_progress(&app, "v1", Path::new("/note.txt"), "renamed.txt", None)
        .await
        .unwrap_err();

    let message = error.to_string();
    assert!(
        message.contains("The renamed copy was created"),
        "{message}"
    );
    assert!(message.contains("could not be fully removed"), "{message}");
    assert!(message.contains("storage timed out"), "{message}");
    assert!(message.contains("old name"), "{message}");
    assert_eq!(
        std::fs::read(root.path().join("note.txt")).unwrap(),
        b"file contents"
    );
    assert_eq!(
        std::fs::read(root.path().join("renamed.txt")).unwrap(),
        b"file contents"
    );
}

#[tokio::test]
async fn a_rename_keeps_the_failing_child_when_deleting_a_folder_file_fails() {
    let root = tempfile::tempdir().unwrap();
    folder_tree(root.path());
    let app = no_rename_app(Arc::new(FailingDeleteOrigin {
        inner: no_rename_origin(root.path()),
        fail_id: ObjectId::from("docs/a.txt"),
        message: "permission denied",
    }));

    let error = rename_with_progress(&app, "v1", Path::new("/docs"), "papers", None)
        .await
        .unwrap_err();

    let message = error.to_string();
    let child = Path::new("docs").join("a.txt").display().to_string();
    assert!(
        message.contains("The renamed copy was created"),
        "{message}"
    );
    assert!(message.contains("could not be fully removed"), "{message}");
    assert!(message.contains("permission denied"), "{message}");
    assert!(message.contains("old name"), "{message}");
    assert!(message.contains(&child), "{message}");
    assert_eq!(
        std::fs::read(root.path().join("docs/a.txt")).unwrap(),
        b"top-level"
    );
    assert_eq!(
        std::fs::read(root.path().join("papers/a.txt")).unwrap(),
        b"top-level"
    );
    assert_eq!(
        std::fs::read(root.path().join("papers/nested/b.txt")).unwrap(),
        b"nested"
    );
}

#[tokio::test]
async fn a_move_across_vaults_keeps_the_copy_when_deleting_the_source_file_fails() {
    let source_root = tempfile::tempdir().unwrap();
    let dest_root = tempfile::tempdir().unwrap();
    std::fs::write(source_root.path().join("note.txt"), b"moving").unwrap();
    let source = Vault::from_parts(
        "source".to_string(),
        Arc::new(FailingDeleteOrigin {
            inner: no_rename_origin(source_root.path()),
            fail_id: ObjectId::from("note.txt"),
            message: "remote timeout",
        }),
        ObjectId::from(""),
    )
    .unwrap();
    let app = App::with_vaults(
        PathBuf::from("/nonexistent/nimbus-snapshot-tests/session.toml"),
        [source, fs_vault("dest", dest_root.path().to_path_buf())],
    )
    .unwrap();

    let error = transfer_paths(
        &app,
        "source",
        Path::new("/note.txt"),
        "dest",
        Path::new("/"),
        true,
        false,
        None,
    )
    .await
    .unwrap_err();

    let message = error.to_string();
    assert!(message.contains("The copy succeeded"), "{message}");
    assert!(message.contains("could not be fully removed"), "{message}");
    assert!(message.contains("remote timeout"), "{message}");
    assert_eq!(
        std::fs::read(source_root.path().join("note.txt")).unwrap(),
        b"moving"
    );
    assert_eq!(
        std::fs::read(dest_root.path().join("note.txt")).unwrap(),
        b"moving"
    );
}

#[tokio::test]
async fn a_rename_keeps_an_ambiguous_s3_leftover_file_under_the_old_name() {
    let origin = Arc::new(AmbiguousOrigin::new(&[
        ("docs", "leftover file"),
        ("docs/report.txt", "report"),
    ]));
    let app = no_rename_app(origin.clone());

    let error = rename_with_progress(&app, "v1", Path::new("/docs"), "papers", None)
        .await
        .unwrap_err();

    let message = error.to_string();
    assert!(message.contains("kept under the old name"), "{message}");
    assert!(message.contains("'docs' (not copied)"), "{message}");
    assert_eq!(origin.file("docs").unwrap(), b"leftover file");
    assert_eq!(origin.file("papers/report.txt").unwrap(), b"report");
    assert_eq!(origin.file("docs/report.txt"), None);
}

#[tokio::test]
async fn a_rename_reports_a_nested_ambiguous_s3_leftover_once_and_removes_its_siblings() {
    let origin = Arc::new(AmbiguousOrigin::new(&[
        ("docs/sub", "leftover file"),
        ("docs/sub/report.txt", "report"),
        ("docs/z.txt", "sibling"),
    ]));
    let app = no_rename_app(origin.clone());

    let error = rename_with_progress(&app, "v1", Path::new("/docs"), "papers", None)
        .await
        .unwrap_err();

    let message = error.to_string();
    let leftover = Path::new("docs").join("sub").display().to_string();
    assert!(
        message.contains(&format!(": '{leftover}' (not copied). ")),
        "{message}"
    );
    assert_eq!(origin.file("docs/sub").unwrap(), b"leftover file");
    assert_eq!(origin.file("docs/z.txt"), None);
    assert_eq!(origin.file("papers/sub/report.txt").unwrap(), b"report");
    assert_eq!(origin.file("papers/z.txt").unwrap(), b"sibling");
}

#[tokio::test]
async fn a_move_within_one_vault_reports_an_ambiguous_s3_leftover_file() {
    let origin = Arc::new(AmbiguousOrigin::new(&[
        ("docs", "leftover file"),
        ("docs/report.txt", "report"),
    ]));
    let app = no_rename_app(origin.clone());

    let error = transfer_paths(
        &app,
        "v1",
        Path::new("/docs"),
        "v1",
        Path::new("/papers"),
        true,
        false,
        None,
    )
    .await
    .unwrap_err();

    let message = error.to_string();
    assert!(message.contains("The copy succeeded"), "{message}");
    assert!(message.contains("'docs' (not copied)"), "{message}");
    assert_eq!(origin.file("docs").unwrap(), b"leftover file");
    assert_eq!(origin.file("papers/report.txt").unwrap(), b"report");
}

#[tokio::test]
async fn remove_copied_removes_an_unchanged_top_level_file() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"), b"one").unwrap();
    let vault = fs_vault("v1", root.path().to_path_buf());
    let top = vault.get_fresh("a.txt").await.unwrap();
    let snapshot = Snapshot::take(&vault, top, None).await.unwrap();

    let leftovers = remove_copied(&vault, &snapshot).await.unwrap();

    assert!(leftovers.is_empty(), "{leftovers:?}");
    assert!(!root.path().join("a.txt").exists());
}

#[tokio::test]
async fn remove_copied_keeps_an_edited_top_level_file_and_reports_it() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"), b"one").unwrap();
    let vault = fs_vault("v1", root.path().to_path_buf());
    let top = vault.get_fresh("a.txt").await.unwrap();
    let snapshot = Snapshot::take(&vault, top, None).await.unwrap();
    std::fs::write(root.path().join("a.txt"), b"much longer now").unwrap();

    let leftovers = remove_copied(&vault, &snapshot).await.unwrap();

    assert_eq!(
        leftovers.items,
        vec![Leftover {
            path: PathBuf::from("a.txt"),
            reason: LeftoverReason::Changed,
        }]
    );
    assert_eq!(
        std::fs::read(root.path().join("a.txt")).unwrap(),
        b"much longer now"
    );
}

#[tokio::test]
async fn remove_copied_treats_a_snapshot_without_comparable_metadata_as_unchanged() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"), b"one").unwrap();
    let vault = fs_vault("v1", root.path().to_path_buf());
    // An origin that reports no size, time or hash on the snapshot side leaves nothing to
    // compare, so the file counts as unchanged rather than leaking the source forever.
    let snapshot = Snapshot {
        object: Object::Leaf {
            name: "a.txt".to_string(),
            id: ObjectId::from("a.txt"),
            meta: Metadata::new(),
        },
        children: Vec::new(),
    };

    let leftovers = remove_copied(&vault, &snapshot).await.unwrap();

    assert!(leftovers.is_empty(), "{leftovers:?}");
    assert!(!root.path().join("a.txt").exists());
}
