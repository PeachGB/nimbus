//! Fixtures shared by the unit tests and the headless window tests: made-up session reports,
//! entries and items, so a view can be fed a listing without a vault behind it.

use std::path::PathBuf;

use crate::browser::{Entry, EntryKind, Item, Location};
use crate::notice::Failure;
use crate::session::{Report, Snapshot};

pub fn entry(name: &str, kind: EntryKind) -> Entry {
    Entry {
        name: name.to_string(),
        kind,
        size: None,
        modified: None,
    }
}

pub fn at(vault: &str, path: &str) -> Location {
    Location {
        vault: Some(vault.to_string()),
        binding: None,
        path: PathBuf::from(path),
    }
}

/// A report of the session at `location`, listing `entries`, with nothing gone wrong.
pub fn report(location: Location, entries: Vec<Entry>) -> Report {
    Report {
        snapshot: Snapshot {
            registered_vaults: vec!["fs-vault".to_string()],
            vaults: vec!["LOCAL".to_string(), "fs-vault".to_string()],
            location,
            listing: Ok(entries),
        },
        failure: None,
        warnings: Vec::new(),
    }
}

pub fn failure(summary: &str) -> Failure {
    Failure {
        summary: summary.to_string(),
        detail: Some("detail".to_string()),
        stale: false,
    }
}

/// The item `name` in `fs-vault:/docs`.
pub fn item(name: &str, kind: EntryKind) -> Item {
    Item {
        vault: "fs-vault".to_string(),
        binding: None,
        path: PathBuf::from("/docs").join(name),
        name: name.to_string(),
        kind,
    }
}

/// `fs-vault:/docs/notes.txt` open in another app as file `id`, its copy at `path`, last seen
/// empty: any content there counts as a new edit.
pub fn opened_at(id: u64, path: &std::path::Path) -> crate::editing::OpenedFile {
    crate::editing::OpenedFile {
        id,
        item: item("notes.txt", EntryKind::File),
        baseline: nimbus_vault::object::Object::Leaf {
            name: "notes.txt".into(),
            id: "docs/notes.txt".into(),
            meta: nimbus_vault::object::Metadata::new(),
        },
        path: path.to_path_buf(),
        seen: crate::editing::Seen {
            modified: None,
            len: 0,
            hash: 0,
        },
    }
}

/// Writes a vault config named `name` rooted at `root` to `config_path`.
pub fn save_vault_config(
    config_path: &std::path::Path,
    name: &str,
    root: &std::path::Path,
) -> std::path::PathBuf {
    use nimbus_vault::config::{OriginConfig, VaultConfig};
    std::fs::create_dir_all(root).unwrap();
    VaultConfig::new(
        name.into(),
        Default::default(),
        OriginConfig::Fs {
            root: root.to_path_buf(),
        },
    )
    .save_new(config_path)
    .unwrap();
    config_path.to_path_buf()
}

/// Rewrites the config already at `config_path` so the same path now names `name` rooted at
/// `root`, the way editing a config and choosing it in Add Existing does.
pub fn reload_vault_config(
    config_path: &std::path::Path,
    name: &str,
    root: &std::path::Path,
) -> std::path::PathBuf {
    use nimbus_vault::config::{OriginConfig, VaultConfig};
    std::fs::create_dir_all(root).unwrap();
    VaultConfig::new(
        name.into(),
        Default::default(),
        OriginConfig::Fs {
            root: root.to_path_buf(),
        },
    )
    .save(config_path)
    .unwrap();
    config_path.to_path_buf()
}

/// The item `name` at `location`, carrying the location's captured vault binding.
pub fn item_in(location: &Location, name: &str, kind: EntryKind) -> Item {
    Item {
        vault: location.vault.clone().expect("a location inside a vault"),
        binding: location.binding.clone(),
        path: location.path.join(name),
        name: name.to_string(),
        kind,
    }
}

/// Forgets `name` in the session's core App and registers a different vault under the same name,
/// returning the replacement vault's root directory.
pub async fn replace_vault(
    session: &crate::session::Session,
    dir: &std::path::Path,
    name: &str,
) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let root = dir.join(format!("{name}-replacement-{id}"));
    let config = dir.join(format!("{name}-replacement-{id}.toml"));
    save_vault_config(&config, name, &root);
    let forgotten = session.clone().forget_vault(name.to_owned()).await;
    forgotten.result.expect("the original vault is registered");
    let added = session.clone().add_vault(config).await;
    added.result.expect("the replacement vault registers");
    root
}

/// Creates isolated fixture vaults and their registry beside the folders. Tests pass their own
/// temp directory so a real App can perform operations without touching the default registry.
pub fn vault_session(dir: &std::path::Path, names: &[&str]) -> crate::session::Session {
    use nimbus_vault::config::{OriginConfig, VaultConfig};
    let mut app = nimbus_core::app::App::with_session_file(dir.join("session.toml"));
    for name in names {
        let root = dir.join(name);
        std::fs::create_dir(&root).unwrap();
        let path = dir.join(format!("{name}.toml"));
        VaultConfig::new(
            (*name).into(),
            Default::default(),
            OriginConfig::Fs { root },
        )
        .save_new(&path)
        .unwrap();
        app.register_vault(path).unwrap();
    }
    crate::session::Session::new(app)
}

/// An app with a local working vault and one peer named `backup`, as the GUI's own wizard
/// would create them: `LOCAL` is the local side of a sync.
pub fn sync_session(dir: &std::path::Path) -> crate::session::Session {
    sync_session_with_peers(dir, &["backup"])
}

/// Like [`sync_session`], with `LOCAL` and each named peer created the same way.
pub fn sync_session_with_peers(dir: &std::path::Path, peers: &[&str]) -> crate::session::Session {
    use nimbus_vault::config::{OriginConfig, VaultConfig};
    let mut app = nimbus_core::app::App::with_session_file(dir.join("session.toml"));
    for name in std::iter::once("LOCAL").chain(peers.iter().copied()) {
        let root = dir.join(name);
        std::fs::create_dir(&root).unwrap();
        let path = dir.join(format!("{name}.toml"));
        VaultConfig::new(name.into(), Default::default(), OriginConfig::Fs { root })
            .save_new(&path)
            .unwrap();
        app.new_vault(path).unwrap();
    }
    crate::session::Session::new(app)
}

/// Waits for a background task that wakes gpui from another thread (the Tokio bridge). GPUI's
/// executor alone is parked; polling lets the Tokio completion arrive.
pub fn wait_for(cx: &gpui::VisualTestContext, ready: impl Fn(&gpui::App) -> bool) {
    use std::time::{Duration, Instant};

    let end = Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        if cx.read(&ready) {
            return;
        }
        assert!(Instant::now() < end, "the background task didn't finish");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Which vault call a [`SlowOrigin`] holds open until released.
#[derive(Clone, Copy)]
pub enum SlowBlock {
    Send,
    Get,
    /// Block only the first `list` call, so a second navigation can complete after release.
    List,
}

/// An fs origin whose chosen call signals [`SlowVault::started`] and waits on
/// [`SlowVault::release`], so a test can keep a transfer (or an edit check) in flight while
/// another GUI operation runs.
struct SlowOrigin {
    inner: nimbus_vault::origin::fs::OriginFileSystem,
    started: std::sync::Arc<tokio::sync::Semaphore>,
    release: std::sync::Arc<tokio::sync::Notify>,
    block: SlowBlock,
    list_blocked: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl nimbus_vault::origin::Origin for SlowOrigin {
    async fn fetch(
        &self,
        id: &nimbus_vault::object::ObjectId,
    ) -> nimbus_vault::VaultResult<nimbus_vault::origin::ByteStream> {
        self.inner.fetch(id).await
    }
    async fn list(
        &self,
        id: &nimbus_vault::object::ObjectId,
    ) -> nimbus_vault::VaultResult<Vec<nimbus_vault::object::Object>> {
        if matches!(self.block, SlowBlock::List)
            && !self
                .list_blocked
                .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            self.started.add_permits(1);
            self.release.notified().await;
        }
        self.inner.list(id).await
    }
    async fn get(
        &self,
        id: &nimbus_vault::object::ObjectId,
    ) -> nimbus_vault::VaultResult<nimbus_vault::object::Object> {
        if matches!(self.block, SlowBlock::Get) {
            self.started.add_permits(1);
            self.release.notified().await;
        }
        self.inner.get(id).await
    }
    async fn put(
        &self,
        object: &mut nimbus_vault::object::Object,
        destination: &nimbus_vault::object::ObjectId,
    ) -> nimbus_vault::VaultResult<nimbus_vault::object::Object> {
        self.inner.put(object, destination).await
    }
    async fn send(
        &self,
        object: &nimbus_vault::object::Object,
        payload: nimbus_vault::origin::ByteStream,
    ) -> nimbus_vault::VaultResult<()> {
        if matches!(self.block, SlowBlock::Send) {
            self.started.add_permits(1);
            self.release.notified().await;
        }
        self.inner.send(object, payload).await
    }
    async fn delete(&self, id: &nimbus_vault::object::ObjectId) -> nimbus_vault::VaultResult<()> {
        self.inner.delete(id).await
    }
}

/// A vault backed by a [`SlowOrigin`] rooted at `root`.
pub struct SlowVault {
    pub vault: nimbus_vault::vault::Vault,
    /// Gains one permit when the blocked call is reached.
    pub started: std::sync::Arc<tokio::sync::Semaphore>,
    /// Release the blocked call with `release.notify_one()`.
    pub release: std::sync::Arc<tokio::sync::Notify>,
}

pub fn slow_vault(name: &str, root: &std::path::Path, block: SlowBlock) -> SlowVault {
    let started = std::sync::Arc::new(tokio::sync::Semaphore::new(0));
    let release = std::sync::Arc::new(tokio::sync::Notify::new());
    let origin = SlowOrigin {
        inner: nimbus_vault::origin::fs::OriginFileSystem::new(root.to_path_buf()),
        started: started.clone(),
        release: release.clone(),
        block,
        list_blocked: std::sync::atomic::AtomicBool::new(false),
    };
    let vault = nimbus_vault::vault::Vault::from_parts(
        name.to_string(),
        std::sync::Arc::new(origin),
        nimbus_vault::object::ObjectId::from(""),
    )
    .unwrap();
    SlowVault {
        vault,
        started,
        release,
    }
}

/// An in-memory vault backed by the filesystem directory `root`.
pub fn fs_vault(name: &str, root: &std::path::Path) -> nimbus_vault::vault::Vault {
    nimbus_vault::vault::Vault::from_parts(
        name.to_string(),
        std::sync::Arc::new(nimbus_vault::origin::fs::OriginFileSystem::new(
            root.to_path_buf(),
        )),
        nimbus_vault::object::ObjectId::from(""),
    )
    .unwrap()
}
