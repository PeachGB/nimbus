use super::*;
use nimbus_vault::vault::{SyncConflict, SyncReport};

fn conflict(id: &str, reason: &str, can_force: bool) -> SyncConflict {
    SyncConflict {
        id: ObjectId::from(id),
        reason: reason.to_string(),
        can_force,
    }
}

#[test]
fn sync_status_without_conflicts_is_just_the_counts() {
    let report = SyncReport {
        copied: vec![ObjectId::from("a")],
        unchanged: 4,
        conflicts: vec![],
    };
    assert_eq!(
        sync_status("pushed", &report),
        "pushed: 1 copied, 4 unchanged"
    );
}

#[test]
fn sync_status_names_each_conflict_with_its_own_reason() {
    // Every conflict used to be called "newer at the destination".
    let report = SyncReport {
        copied: vec![],
        unchanged: 0,
        conflicts: vec![
            conflict(
                "thing",
                "a file here, a directory at the destination",
                false,
            ),
            conflict(
                "link",
                "leaves the vault (a symlink pointing outside it); skipped",
                false,
            ),
        ],
    };
    let status = sync_status("pulled", &report);
    assert!(
        status.contains("thing (a file here, a directory at the destination)"),
        "{status}"
    );
    assert!(status.contains("link (leaves the vault"), "{status}");
    assert!(!status.contains("newer at the destination"), "{status}");
    // None of these can be forced, so no --force hint.
    assert!(!status.contains("--force"), "{status}");
}

#[test]
fn sync_status_hints_at_force_only_when_something_can_be_forced() {
    let report = SyncReport {
        copied: vec![],
        unchanged: 0,
        conflicts: vec![
            conflict("notes.txt", "newer at the destination", true),
            conflict(
                "thing",
                "a file here, a directory at the destination",
                false,
            ),
        ],
    };
    assert!(sync_status("pushed", &report).contains("--force"));
}

#[test]
fn startup_warnings_end_up_in_the_status_bar_text() {
    // What `App::default` puts in `status`: the TUI owns the terminal, so nothing it would
    // print could be seen.
    assert_eq!(with_warnings(None, vec![]), None);
    assert_eq!(
        with_warnings(None, vec!["WARNING: a".into(), "NOTE: b".into()]),
        Some("WARNING: a  ·  NOTE: b".to_string())
    );
    assert_eq!(
        with_warnings(Some("vault registered".into()), vec!["WARNING: key".into()]),
        Some("vault registered  ·  WARNING: key".to_string())
    );
}

#[test]
fn a_creator_wizard_that_kept_a_key_says_so_in_the_status_bar() {
    let kept = CreatorOutcome {
        config: None,
        unsaved_key_file: Some(PathBuf::from("/keys/v.key")),
    };
    assert_eq!(
        unsaved_key_status(&kept),
        Some(nimbus_creator::kept_key_notice(std::path::Path::new(
            "/keys/v.key"
        )))
    );

    let cancelled = CreatorOutcome {
        config: None,
        unsaved_key_file: None,
    };
    assert_eq!(unsaved_key_status(&cancelled), None);
}

// --- background queue flows through the TUI ---

use futures::stream;
use nimbus_core::app::App as CoreApp;
use nimbus_core::queue::MAX_QUEUED_JOBS;
use nimbus_vault::{
    VaultResult,
    error::VaultError,
    object::{Object, ObjectId},
    origin::{ByteStream, Origin, fs::OriginFileSystem},
    vault::Vault,
};
use std::{sync::Arc, time::Duration};
use tokio::sync::Notify;

fn test_fs_vault(name: &str, root: PathBuf) -> Vault {
    let origin = OriginFileSystem::new(root);
    Vault::from_parts(name.to_string(), Arc::new(origin), ObjectId::from("")).unwrap()
}

/// An fs origin that pauses a fetch between its two halves, so a running copy can be held
/// deterministically and cancelled mid-stream in a TUI test.
struct GatedOrigin {
    inner: OriginFileSystem,
    root: PathBuf,
    paused: Arc<Notify>,
    release: Arc<Notify>,
}

impl GatedOrigin {
    fn new(root: PathBuf, paused: Arc<Notify>, release: Arc<Notify>) -> Self {
        GatedOrigin {
            inner: OriginFileSystem::new(root.clone()),
            root,
            paused,
            release,
        }
    }
}

#[async_trait::async_trait]
impl Origin for GatedOrigin {
    async fn fetch(&self, id: &ObjectId) -> VaultResult<ByteStream> {
        let relative = id.as_str().trim_start_matches('/').trim_end_matches('/');
        let path = if relative.is_empty() {
            self.root.clone()
        } else {
            self.root.join(relative)
        };
        let bytes = std::fs::read(&path).map_err(|_| VaultError::NotFound(id.to_string()))?;
        let split = (bytes.len() / 2)
            .max(1)
            .min(bytes.len().saturating_sub(1).max(1));
        let first = bytes::Bytes::copy_from_slice(&bytes[..split]);
        let second = bytes::Bytes::copy_from_slice(&bytes[split..]);
        let paused = self.paused.clone();
        let release = self.release.clone();
        let gated = stream::unfold((0u8, first, second), move |(step, first, second)| {
            let paused = paused.clone();
            let release = release.clone();
            async move {
                match step {
                    0 => Some((Ok(first.clone()), (1, first, second))),
                    1 => {
                        paused.notify_one();
                        release.notified().await;
                        Some((Ok(second.clone()), (2, first, second)))
                    }
                    _ => None,
                }
            }
        });
        Ok(Box::pin(gated))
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

async fn pump_until_idle(app: &mut App) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if app.jobs.running().is_none() && app.jobs.waiting() == 0 {
            return;
        }
        let timeout = deadline.saturating_duration_since(tokio::time::Instant::now());
        let event = tokio::time::timeout(timeout, app.job_events.recv())
            .await
            .expect("timed out waiting for the background queue")
            .expect("job event channel closed");
        app.handle_job_event(event).await;
    }
}

async fn wait_paused(paused: &Notify) {
    tokio::time::timeout(Duration::from_secs(10), paused.notified())
        .await
        .expect("the gated copy never paused");
}

#[tokio::test]
async fn a_long_operation_is_queued_and_finishes_with_a_plain_status_and_refresh() {
    let root = tempfile::tempdir().unwrap();
    let mut nimbus = CoreApp::with_vaults(
        PathBuf::from("/nonexistent/nimbus-tui-tests/session.toml"),
        [test_fs_vault("v1", root.path().to_path_buf())],
    )
    .unwrap();
    nimbus.select("v1".into()).unwrap();
    let mut app = App::test_with_nimbus(nimbus);
    app.mode = AppMode::Vault("v1".into());

    app.apply_app_event(AppEvent::Mkdir {
        path: "newdir".into(),
        vault: None,
    })
    .await;
    assert!(
        app.jobs.running().is_some() || app.jobs.waiting() > 0,
        "mkdir should have been submitted as a background job"
    );
    pump_until_idle(&mut app).await;

    assert!(root.path().join("newdir").is_dir());
    assert_eq!(app.status.as_deref(), Some("created ok"));
    assert!(
        app.objects
            .iter()
            .any(|object| object.get_name() == "newdir"),
        "the listing wasn't refreshed after the job finished: {:?}",
        app.objects
    );
}

#[tokio::test]
async fn a_failed_job_shows_its_plain_error_and_the_next_job_still_runs() {
    let root = tempfile::tempdir().unwrap();
    let mut nimbus = CoreApp::with_vaults(
        PathBuf::from("/nonexistent/nimbus-tui-tests/session.toml"),
        [test_fs_vault("v1", root.path().to_path_buf())],
    )
    .unwrap();
    nimbus.select("v1".into()).unwrap();
    let mut app = App::test_with_nimbus(nimbus);
    app.mode = AppMode::Vault("v1".into());

    app.apply_app_event(AppEvent::Delete {
        path: "missing.txt".into(),
        vault: None,
        force: false,
    })
    .await;
    pump_until_idle(&mut app).await;
    let status = app.status.clone().unwrap_or_default();
    assert!(
        status.contains("not found") || status.contains("missing"),
        "{status}"
    );

    app.apply_app_event(AppEvent::Mkdir {
        path: "after".into(),
        vault: None,
    })
    .await;
    pump_until_idle(&mut app).await;
    assert_eq!(app.status.as_deref(), Some("created ok"));
    assert!(root.path().join("after").is_dir());
}

fn write_tui_config(path: &std::path::Path, name: &str, root: &std::path::Path) {
    std::fs::create_dir_all(root).unwrap();
    nimbus_vault::config::VaultConfig::new(
        name.to_string(),
        ObjectId::default(),
        nimbus_vault::config::OriginConfig::Fs {
            root: root.to_path_buf(),
        },
    )
    .save_new(path)
    .unwrap();
}

/// A TUI browsing vault A at its root, with a listed object, a mark and a filter that the
/// reload must retire. The config lives in the test's temporary directory.
async fn browsing_vault_a(dir: &std::path::Path) -> (App, PathBuf) {
    let root = dir.join("A");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("notes.txt"), b"notes").unwrap();
    std::fs::write(root.join("other.txt"), b"other").unwrap();
    let config = dir.join("A.toml");
    write_tui_config(&config, "A", &root);
    let mut nimbus = CoreApp::with_session_file(dir.join("session.toml"));
    nimbus.register_vault(config.clone()).unwrap();
    nimbus.select("A".into()).unwrap();
    let mut app = App::test_with_nimbus(nimbus);
    app.mode = AppMode::Vault("A".into());
    app.refresh_objects().await;
    assert!(!app.objects.is_empty());
    app.marked.insert("notes.txt".into());
    app.filter = Some("notes".into());
    app.filtering = true;
    (app, config)
}

fn assert_cleared_root(app: &App, status: &str) {
    assert_eq!(app.mode, AppMode::Root);
    assert!(app.objects.is_empty());
    assert!(app.visible.is_empty());
    assert!(app.marked.is_empty());
    assert!(app.filter.is_none());
    assert!(!app.filtering);
    assert_eq!(app.nimbus.current_vault(), None);
    assert!(
        app.status
            .as_deref()
            .is_some_and(|text| text.contains(status)),
        "{:?}",
        app.status
    );
    assert!(app.vaults.iter().any(|name| name == "A"));
}

#[tokio::test]
async fn reloading_the_browsed_vault_after_editing_its_config_returns_to_a_cleared_root() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, config) = browsing_vault_a(dir.path()).await;
    let new_root = dir.path().join("A-new");
    std::fs::create_dir_all(&new_root).unwrap();
    nimbus_vault::config::VaultConfig::new(
        "A".to_string(),
        ObjectId::default(),
        nimbus_vault::config::OriginConfig::Fs { root: new_root },
    )
    .save(&config)
    .unwrap();

    app.apply_app_event(AppEvent::New {
        path: Some(config.to_string_lossy().into_owned()),
    })
    .await;
    assert_cleared_root(&app, "vault registered");
}

#[tokio::test]
async fn reloading_the_browsed_vault_from_an_unchanged_config_returns_to_a_cleared_root() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, config) = browsing_vault_a(dir.path()).await;

    app.apply_app_event(AppEvent::New {
        path: Some(config.to_string_lossy().into_owned()),
    })
    .await;
    assert_cleared_root(&app, "vault registered");
}

#[tokio::test]
async fn the_creator_wizard_reloading_the_browsed_vault_returns_to_a_cleared_root() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, config) = browsing_vault_a(dir.path()).await;

    app.finish_creator_wizard(CreatorOutcome {
        config: Some(config),
        unsaved_key_file: None,
    });
    assert_cleared_root(&app, "vault created");
}

#[tokio::test]
async fn registering_another_vault_keeps_the_browsed_vault_view() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _config_a) = browsing_vault_a(dir.path()).await;
    let config_b = dir.path().join("B.toml");
    write_tui_config(&config_b, "B", &dir.path().join("B"));

    app.apply_app_event(AppEvent::New {
        path: Some(config_b.to_string_lossy().into_owned()),
    })
    .await;

    assert_eq!(app.mode, AppMode::Vault("A".into()));
    assert_eq!(app.nimbus.current_vault().as_deref(), Some("A"));
    let names: Vec<_> = app
        .objects
        .iter()
        .map(|object| object.get_name().to_string())
        .collect();
    assert!(names.contains(&"notes.txt".to_string()), "{names:?}");
    assert!(app.marked.contains("notes.txt"));
    assert_eq!(app.filter.as_deref(), Some("notes"));
    assert!(app.filtering);
    assert!(
        app.status
            .as_deref()
            .is_some_and(|text| text.contains("vault registered")),
        "{:?}",
        app.status
    );
    assert!(app.vaults.iter().any(|name| name == "B"));
}

#[tokio::test]
async fn a_queued_delete_is_refused_after_its_vault_is_forgotten_and_reregistered() {
    let dir = tempfile::tempdir().unwrap();
    let old_root = dir.path().join("old");
    let new_root = dir.path().join("new");
    std::fs::create_dir_all(&old_root).unwrap();
    std::fs::create_dir_all(&new_root).unwrap();
    std::fs::write(old_root.join("notes"), b"old").unwrap();
    std::fs::write(new_root.join("notes"), b"new").unwrap();
    let write_config = |file: &str, root: &std::path::Path| {
        let path = dir.path().join(file);
        nimbus_vault::config::VaultConfig::new(
            "A".to_string(),
            ObjectId::default(),
            nimbus_vault::config::OriginConfig::Fs {
                root: root.to_path_buf(),
            },
        )
        .save_new(&path)
        .unwrap();
        path
    };
    let old_cfg = write_config("old.toml", &old_root);
    let new_cfg = write_config("new.toml", &new_root);

    let mut nimbus = CoreApp::with_session_file(dir.path().join("session.toml"));
    nimbus.register_vault(old_cfg).unwrap();
    nimbus.select("A".into()).unwrap();
    let mut app = App::test_with_nimbus(nimbus);
    app.mode = AppMode::Vault("A".into());

    let handle = app.nimbus.handle();
    let gate = handle.lock_writes().await;
    app.apply_app_event(AppEvent::Delete {
        path: "notes".into(),
        vault: None,
        force: false,
    })
    .await;
    app.apply_app_event(AppEvent::Forget { vault: "A".into() })
        .await;
    app.apply_app_event(AppEvent::New {
        path: Some(new_cfg.to_string_lossy().into_owned()),
    })
    .await;
    drop(gate);
    pump_until_idle(&mut app).await;

    let status = app.status.clone().unwrap_or_default();
    assert!(
        status.contains("forgotten or replaced after this was planned"),
        "{status}"
    );
    assert!(status.contains("nothing was changed"), "{status}");
    assert_eq!(std::fs::read(old_root.join("notes")).unwrap(), b"old");
    assert_eq!(std::fs::read(new_root.join("notes")).unwrap(), b"new");
}

async fn pasted_entry_is_refused_after_yanked_vault_is_replaced(cut: bool) {
    let dir = tempfile::tempdir().unwrap();
    let old_root = dir.path().join("old");
    let new_root = dir.path().join("new");
    let b_root = dir.path().join("b");
    std::fs::create_dir_all(&old_root).unwrap();
    std::fs::create_dir_all(&new_root).unwrap();
    std::fs::create_dir_all(&b_root).unwrap();
    std::fs::write(old_root.join("notes"), b"old").unwrap();
    std::fs::write(new_root.join("notes"), b"new").unwrap();
    let write_config = |file: &str, name: &str, root: &std::path::Path| {
        let path = dir.path().join(file);
        nimbus_vault::config::VaultConfig::new(
            name.to_string(),
            ObjectId::default(),
            nimbus_vault::config::OriginConfig::Fs {
                root: root.to_path_buf(),
            },
        )
        .save_new(&path)
        .unwrap();
        path
    };
    let old_cfg = write_config("old.toml", "A", &old_root);
    let new_cfg = write_config("new.toml", "A", &new_root);
    let b_cfg = write_config("b.toml", "B", &b_root);

    let mut nimbus = CoreApp::with_session_file(dir.path().join("session.toml"));
    nimbus.register_vault(old_cfg).unwrap();
    nimbus.register_vault(b_cfg).unwrap();
    nimbus.select("A".into()).unwrap();
    let mut app = App::test_with_nimbus(nimbus);
    app.mode = AppMode::Vault("A".into());
    app.refresh_objects().await;
    assert_eq!(
        app.selected_object().map(Object::get_name).as_deref(),
        Some("notes")
    );

    app.yank(cut);
    assert!(app.clipboard.is_some());
    app.apply_app_event(AppEvent::Forget { vault: "A".into() })
        .await;
    app.apply_app_event(AppEvent::New {
        path: Some(new_cfg.to_string_lossy().into_owned()),
    })
    .await;
    app.apply_app_event(AppEvent::Cd { path: None }).await;
    app.apply_app_event(AppEvent::Cd {
        path: Some("B".into()),
    })
    .await;
    assert_eq!(app.nimbus.current_vault().as_deref(), Some("B"));

    app.paste().await;
    pump_until_idle(&mut app).await;

    let status = app.status.clone().unwrap_or_default();
    assert!(status.contains("forgotten or replaced"), "{status}");
    assert!(status.contains("nothing was changed"), "{status}");
    assert_eq!(std::fs::read(old_root.join("notes")).unwrap(), b"old");
    assert_eq!(std::fs::read(new_root.join("notes")).unwrap(), b"new");
    assert!(
        !b_root.join("notes").exists(),
        "a stale paste must not write to the destination (cut={cut})"
    );
    assert!(
        app.clipboard.is_some(),
        "a refused paste must leave the clipboard alone"
    );
}

#[tokio::test]
async fn a_pasted_cut_is_refused_after_the_yanked_vault_is_forgotten_and_replaced() {
    pasted_entry_is_refused_after_yanked_vault_is_replaced(true).await;
}

#[tokio::test]
async fn a_pasted_copy_is_refused_after_the_yanked_vault_is_forgotten_and_replaced() {
    pasted_entry_is_refused_after_yanked_vault_is_replaced(false).await;
}

#[tokio::test]
async fn cancelling_a_running_job_shows_cancelling_then_cancelled() {
    let src_root = tempfile::tempdir().unwrap();
    let dst_root = tempfile::tempdir().unwrap();
    std::fs::write(src_root.path().join("big.txt"), b"abcdefgh").unwrap();
    let paused = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let src = Vault::from_parts(
        "src".to_string(),
        Arc::new(GatedOrigin::new(
            src_root.path().to_path_buf(),
            paused.clone(),
            release.clone(),
        )),
        ObjectId::from(""),
    )
    .unwrap();
    let dst = test_fs_vault("dst", dst_root.path().to_path_buf());
    let mut nimbus = CoreApp::with_vaults(
        PathBuf::from("/nonexistent/nimbus-tui-tests/session.toml"),
        [src, dst],
    )
    .unwrap();
    nimbus.select("dst".into()).unwrap();
    let mut app = App::test_with_nimbus(nimbus);
    app.mode = AppMode::Vault("dst".into());

    app.apply_app_event(AppEvent::Cp {
        path: "src:/big.txt".into(),
        destination: "dst:/".into(),
        vault: None,
    })
    .await;
    wait_paused(&paused).await;
    assert!(app.cancel_running_job().await);
    assert!(
        app.status
            .as_deref()
            .unwrap_or_default()
            .contains("cancelling"),
        "{:?}",
        app.status
    );
    assert!(app.jobs.running().is_some_and(|job| job.cancel_requested));
    release.notify_one();
    pump_until_idle(&mut app).await;

    assert_eq!(app.status.as_deref(), Some("cancelled"));
    assert!(!dst_root.path().join("big.txt").exists());
    assert_eq!(
        std::fs::read(src_root.path().join("big.txt")).unwrap(),
        b"abcdefgh"
    );
}

#[tokio::test]
async fn esc_cancels_a_running_job_before_quitting_or_navigating() {
    let src_root = tempfile::tempdir().unwrap();
    let dst_root = tempfile::tempdir().unwrap();
    std::fs::write(src_root.path().join("big.txt"), b"abcdefgh").unwrap();
    let paused = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let src = Vault::from_parts(
        "src".to_string(),
        Arc::new(GatedOrigin::new(
            src_root.path().to_path_buf(),
            paused.clone(),
            release.clone(),
        )),
        ObjectId::from(""),
    )
    .unwrap();
    let dst = test_fs_vault("dst", dst_root.path().to_path_buf());
    let mut nimbus = CoreApp::with_vaults(
        PathBuf::from("/nonexistent/nimbus-tui-tests/session.toml"),
        [src, dst],
    )
    .unwrap();
    nimbus.select("dst".into()).unwrap();
    let mut app = App::test_with_nimbus(nimbus);
    app.mode = AppMode::Vault("dst".into());

    app.apply_app_event(AppEvent::Cp {
        path: "src:/big.txt".into(),
        destination: "dst:/".into(),
        vault: None,
    })
    .await;
    wait_paused(&paused).await;
    // In a vault listing, Esc cancels the running job instead of going up.
    app.escape_vault().await;
    assert!(app.jobs.running().is_some_and(|job| job.cancel_requested));
    assert_eq!(app.nimbus.pwd(), "/", "Esc must not also navigate");
    release.notify_one();
    pump_until_idle(&mut app).await;
    assert_eq!(app.status.as_deref(), Some("cancelled"));

    // On the vault list, Esc cancels instead of quitting; nothing running still quits.
    app.mode = AppMode::Root;
    app.apply_app_event(AppEvent::Cp {
        path: "src:/big.txt".into(),
        destination: "dst:/".into(),
        vault: None,
    })
    .await;
    wait_paused(&paused).await;
    app.handle_key_root(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Esc,
        crossterm::event::KeyModifiers::NONE,
    ))
    .await
    .unwrap();
    assert!(app.jobs.running().is_some_and(|job| job.cancel_requested));
    assert_eq!(
        app.mode,
        AppMode::Root,
        "Esc must not quit while cancelling"
    );
    release.notify_one();
    pump_until_idle(&mut app).await;
    assert_eq!(app.status.as_deref(), Some("cancelled"));

    app.handle_key_root(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Esc,
        crossterm::event::KeyModifiers::NONE,
    ))
    .await
    .unwrap();
    // Nothing read the event channel in this headless test; quitting sends an AppEvent::Quit
    // into it, while the mode stays unchanged until the event loop drains it.
    assert!(app.jobs.running().is_none());
}

#[tokio::test]
async fn a_full_queue_rejects_paste_and_leaves_clipboard_and_marks_untouched() {
    let src_root = tempfile::tempdir().unwrap();
    let dst_root = tempfile::tempdir().unwrap();
    std::fs::write(src_root.path().join("big.txt"), b"abcdefgh").unwrap();
    let paused = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let src = Vault::from_parts(
        "src".to_string(),
        Arc::new(GatedOrigin::new(
            src_root.path().to_path_buf(),
            paused.clone(),
            release.clone(),
        )),
        ObjectId::from(""),
    )
    .unwrap();
    let dst = test_fs_vault("dst", dst_root.path().to_path_buf());
    let mut nimbus = CoreApp::with_vaults(
        PathBuf::from("/nonexistent/nimbus-tui-tests/session.toml"),
        [src, dst],
    )
    .unwrap();
    nimbus.select("dst".into()).unwrap();
    let mut app = App::test_with_nimbus(nimbus);
    app.mode = AppMode::Vault("dst".into());

    app.apply_app_event(AppEvent::Cp {
        path: "src:/big.txt".into(),
        destination: "dst:/".into(),
        vault: None,
    })
    .await;
    wait_paused(&paused).await;
    for index in 0..MAX_QUEUED_JOBS {
        let operation = app
            .nimbus
            .plan_mkdir(format!("/q{index}"), Some("dst".into()))
            .unwrap();
        assert!(app.enqueue_operations(vec![operation], None));
    }
    assert_eq!(app.jobs.waiting(), MAX_QUEUED_JOBS);

    app.clipboard = Some(Clipboard {
        entries: vec![ClipboardEntry {
            vault: app.nimbus.bind("dst").unwrap(),
            path: PathBuf::from("/big.txt"),
            name: "big.txt".into(),
        }],
        cut: true,
    });
    app.marked.insert("keep-me".into());
    app.paste().await;

    assert!(
        app.status
            .as_deref()
            .unwrap_or_default()
            .contains("queue is full"),
        "{:?}",
        app.status
    );
    assert!(app.clipboard.is_some(), "clipboard changed on rejection");
    assert!(app.marked.contains("keep-me"), "marks changed on rejection");
    assert_eq!(app.jobs.waiting(), MAX_QUEUED_JOBS);

    release.notify_one();
    pump_until_idle(&mut app).await;
    assert!(app.clipboard.is_some(), "the rejected paste never ran");
    for index in 0..MAX_QUEUED_JOBS {
        assert!(dst_root.path().join(format!("q{index}")).is_dir());
    }
}

#[tokio::test]
async fn shutdown_cancels_queued_and_running_jobs_and_waits_for_cleanup() {
    let src_root = tempfile::tempdir().unwrap();
    let dst_root = tempfile::tempdir().unwrap();
    std::fs::write(src_root.path().join("big.txt"), b"abcdefgh").unwrap();
    let paused = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let src = Vault::from_parts(
        "src".to_string(),
        Arc::new(GatedOrigin::new(
            src_root.path().to_path_buf(),
            paused.clone(),
            release.clone(),
        )),
        ObjectId::from(""),
    )
    .unwrap();
    let dst = test_fs_vault("dst", dst_root.path().to_path_buf());
    let mut nimbus = CoreApp::with_vaults(
        PathBuf::from("/nonexistent/nimbus-tui-tests/session.toml"),
        [src, dst],
    )
    .unwrap();
    nimbus.select("dst".into()).unwrap();
    let mut app = App::test_with_nimbus(nimbus);
    app.mode = AppMode::Vault("dst".into());

    app.apply_app_event(AppEvent::Cp {
        path: "src:/big.txt".into(),
        destination: "dst:/".into(),
        vault: None,
    })
    .await;
    wait_paused(&paused).await;
    let queued = app
        .nimbus
        .plan_mkdir("/queued".into(), Some("dst".into()))
        .unwrap();
    assert!(app.enqueue_operations(vec![queued], None));
    app.status = Some("before quitting".into());
    app.clipboard = Some(Clipboard {
        entries: vec![ClipboardEntry {
            vault: app.nimbus.bind("dst").unwrap(),
            path: PathBuf::from("/big.txt"),
            name: "big.txt".into(),
        }],
        cut: true,
    });
    let release_later = release.clone();
    let unlock = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        release_later.notify_one();
    });
    app.shutdown_jobs().await;
    unlock.await.unwrap();

    // Shutdown drains events only to unblock delivery; it must not run UI completion handling.
    assert_eq!(app.status.as_deref(), Some("before quitting"));
    assert!(app.clipboard.is_some(), "shutdown touched the clipboard");
    assert_eq!(app.jobs.waiting(), 0);
    assert!(!dst_root.path().join("queued").exists());
    assert!(!dst_root.path().join("big.txt").exists());
    assert_eq!(
        std::fs::read(src_root.path().join("big.txt")).unwrap(),
        b"abcdefgh"
    );
}

#[tokio::test]
async fn a_terminal_error_still_cancels_and_waits_for_background_jobs() {
    let src_root = tempfile::tempdir().unwrap();
    let dst_root = tempfile::tempdir().unwrap();
    std::fs::write(src_root.path().join("big.txt"), b"abcdefgh").unwrap();
    let paused = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let src = Vault::from_parts(
        "src".to_string(),
        Arc::new(GatedOrigin::new(
            src_root.path().to_path_buf(),
            paused.clone(),
            release.clone(),
        )),
        ObjectId::from(""),
    )
    .unwrap();
    let dst = test_fs_vault("dst", dst_root.path().to_path_buf());
    let mut nimbus = CoreApp::with_vaults(
        PathBuf::from("/nonexistent/nimbus-tui-tests/session.toml"),
        [src, dst],
    )
    .unwrap();
    nimbus.select("dst".into()).unwrap();
    let mut app = App::test_with_nimbus(nimbus);
    app.mode = AppMode::Vault("dst".into());
    app.apply_app_event(AppEvent::Cp {
        path: "src:/big.txt".into(),
        destination: "dst:/".into(),
        vault: None,
    })
    .await;
    wait_paused(&paused).await;

    let release_later = release.clone();
    let unlock = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        release_later.notify_one();
    });
    let result = app
        .finish_run(Err(color_eyre::eyre::eyre!("terminal failed")))
        .await;
    unlock.await.unwrap();
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("terminal failed"));
    assert_eq!(app.jobs.waiting(), 0);
    assert!(app.jobs.running().is_none());
    assert!(!dst_root.path().join("big.txt").exists());
    assert_eq!(
        std::fs::read(src_root.path().join("big.txt")).unwrap(),
        b"abcdefgh"
    );
}

#[tokio::test]
async fn a_four_line_status_stays_visible_above_the_running_job_bar() {
    let src_root = tempfile::tempdir().unwrap();
    let dst_root = tempfile::tempdir().unwrap();
    std::fs::write(src_root.path().join("big.txt"), b"abcdefgh").unwrap();
    let paused = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let src = Vault::from_parts(
        "src".to_string(),
        Arc::new(GatedOrigin::new(
            src_root.path().to_path_buf(),
            paused.clone(),
            release.clone(),
        )),
        ObjectId::from(""),
    )
    .unwrap();
    let dst = test_fs_vault("dst", dst_root.path().to_path_buf());
    let mut nimbus = CoreApp::with_vaults(
        PathBuf::from("/nonexistent/nimbus-tui-tests/session.toml"),
        [src, dst],
    )
    .unwrap();
    nimbus.select("dst".into()).unwrap();
    let mut app = App::test_with_nimbus(nimbus);
    app.mode = AppMode::Vault("dst".into());
    app.apply_app_event(AppEvent::Cp {
        path: "src:/big.txt".into(),
        destination: "dst:/".into(),
        vault: None,
    })
    .await;
    wait_paused(&paused).await;
    app.status =
        Some("AAAAAAAAAAAAAAAAAA BBBBBBBBBBBBBBBBBB CCCCCCCCCCCCCCCCCC DDDDDDDDDDDDDDDDDD".into());

    let area = ratatui::layout::Rect::new(0, 0, 20, 10);
    let mut buffer = ratatui::buffer::Buffer::empty(area);
    ratatui::widgets::Widget::render(&mut app, area, &mut buffer);
    let rendered: String = buffer
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<Vec<_>>()
        .join("");
    assert!(
        rendered.contains("DDDDDDDDDDDDDDDDDD"),
        "the last wrapped status line was hidden below the job bar: {rendered:?}"
    );

    let release_later = release.clone();
    let unlock = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        release_later.notify_one();
    });
    app.shutdown_jobs().await;
    unlock.await.unwrap();
}

#[tokio::test]
async fn a_tall_idle_status_still_hides_its_fifth_line() {
    let mut nimbus = CoreApp::with_vaults(
        PathBuf::from("/nonexistent/nimbus-tui-tests/session.toml"),
        Vec::<Vault>::new(),
    )
    .unwrap();
    nimbus.select("unused".into()).ok();
    let mut app = App::test_with_nimbus(nimbus);
    app.status = Some(
        "AAAAAAAAAAAAAAAAAA BBBBBBBBBBBBBBBBBB CCCCCCCCCCCCCCCCCC DDDDDDDDDDDDDDDDDD EEEEEEEEEEEEEEEEEE"
            .into(),
    );

    let area = ratatui::layout::Rect::new(0, 0, 20, 10);
    let mut buffer = ratatui::buffer::Buffer::empty(area);
    ratatui::widgets::Widget::render(&mut app, area, &mut buffer);
    let rendered: String = buffer
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<Vec<_>>()
        .join("");
    assert!(rendered.contains("DDDDDDDDDDDDDDDDDD"), "{rendered:?}");
    assert!(
        !rendered.contains("EEEEEEEEEEEEEEEEEE"),
        "a fifth status line must not grow the idle footer past four rows: {rendered:?}"
    );
}

#[tokio::test]
async fn confirming_a_file_delete_then_replacing_it_with_a_folder_keeps_the_folder_and_surfaces_the_error()
 {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("victim.txt"), b"was a file").unwrap();
    let mut nimbus = CoreApp::with_vaults(
        PathBuf::from("/nonexistent/nimbus-tui-tests/session.toml"),
        [test_fs_vault("v1", root.path().to_path_buf())],
    )
    .unwrap();
    nimbus.select("v1".into()).unwrap();
    let mut app = App::test_with_nimbus(nimbus);
    app.mode = AppMode::Vault("v1".into());
    app.refresh_objects().await;
    app.marked.insert("victim.txt".into());

    app.confirm_delete();
    assert!(app.confirm.is_some());

    // After the confirm was armed, the file was replaced by a non-empty folder.
    std::fs::remove_file(root.path().join("victim.txt")).unwrap();
    std::fs::create_dir(root.path().join("victim.txt")).unwrap();
    std::fs::write(root.path().join("victim.txt/keep.txt"), b"keep").unwrap();

    app.handle_key_confirm(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char('y'),
        crossterm::event::KeyModifiers::NONE,
    ))
    .await;
    pump_until_idle(&mut app).await;

    assert!(root.path().join("victim.txt").is_dir());
    assert_eq!(
        std::fs::read(root.path().join("victim.txt/keep.txt")).unwrap(),
        b"keep"
    );
    let status = app.status.clone().unwrap_or_default();
    assert!(
        status.contains("was a file when you confirmed deleting it and is now a folder"),
        "{status}"
    );
}

#[tokio::test]
async fn a_mixed_marked_delete_removes_the_folder_when_only_the_file_was_swapped() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("folder")).unwrap();
    std::fs::write(root.path().join("folder/inside.txt"), b"inside").unwrap();
    std::fs::write(root.path().join("victim.txt"), b"was a file").unwrap();
    let mut nimbus = CoreApp::with_vaults(
        PathBuf::from("/nonexistent/nimbus-tui-tests/session.toml"),
        [test_fs_vault("v1", root.path().to_path_buf())],
    )
    .unwrap();
    nimbus.select("v1".into()).unwrap();
    let mut app = App::test_with_nimbus(nimbus);
    app.mode = AppMode::Vault("v1".into());
    app.refresh_objects().await;
    app.marked.insert("folder".into());
    app.marked.insert("victim.txt".into());

    app.confirm_delete();
    assert!(app.confirm.is_some());

    std::fs::remove_file(root.path().join("victim.txt")).unwrap();
    std::fs::create_dir(root.path().join("victim.txt")).unwrap();
    std::fs::write(root.path().join("victim.txt/keep.txt"), b"keep").unwrap();

    app.handle_key_confirm(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char('y'),
        crossterm::event::KeyModifiers::NONE,
    ))
    .await;
    pump_until_idle(&mut app).await;

    // Folders sort before files, so the folder's delete runs before the swapped file is refused.
    assert!(!root.path().join("folder").exists());
    assert!(root.path().join("victim.txt").is_dir());
    assert_eq!(
        std::fs::read(root.path().join("victim.txt/keep.txt")).unwrap(),
        b"keep"
    );
    let status = app.status.clone().unwrap_or_default();
    assert!(
        status.contains("was a file when you confirmed deleting it and is now a folder"),
        "{status}"
    );
}

#[tokio::test]
async fn bulk_delete_of_more_than_the_queue_limit_is_one_atomic_job() {
    let root = tempfile::tempdir().unwrap();
    let names: Vec<String> = (0..MAX_QUEUED_JOBS + 4)
        .map(|index| format!("file{index:02}.txt"))
        .collect();
    for name in &names {
        std::fs::write(root.path().join(name), b"x").unwrap();
    }
    let mut nimbus = CoreApp::with_vaults(
        PathBuf::from("/nonexistent/nimbus-tui-tests/session.toml"),
        [test_fs_vault("v1", root.path().to_path_buf())],
    )
    .unwrap();
    nimbus.select("v1".into()).unwrap();
    let mut app = App::test_with_nimbus(nimbus);
    app.mode = AppMode::Vault("v1".into());
    app.refresh_objects().await;
    for name in &names {
        app.marked.insert(name.clone());
    }

    app.confirm_delete();
    assert!(app.confirm.is_some());
    app.handle_key_confirm(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char('y'),
        crossterm::event::KeyModifiers::NONE,
    ))
    .await;
    pump_until_idle(&mut app).await;

    assert_eq!(app.status.as_deref(), Some("deleted ok"));
    for name in &names {
        assert!(!root.path().join(name).exists(), "{name} still exists");
    }
    assert!(app.marked.is_empty(), "marks not pruned after deletion");
}

#[tokio::test]
async fn bulk_delete_is_rejected_whole_when_the_waiting_queue_is_full() {
    let src_root = tempfile::tempdir().unwrap();
    let dst_root = tempfile::tempdir().unwrap();
    std::fs::write(src_root.path().join("big.txt"), b"abcdefgh").unwrap();
    std::fs::write(dst_root.path().join("keep1.txt"), b"1").unwrap();
    std::fs::write(dst_root.path().join("keep2.txt"), b"2").unwrap();
    let paused = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let src = Vault::from_parts(
        "src".to_string(),
        Arc::new(GatedOrigin::new(
            src_root.path().to_path_buf(),
            paused.clone(),
            release.clone(),
        )),
        ObjectId::from(""),
    )
    .unwrap();
    let dst = test_fs_vault("dst", dst_root.path().to_path_buf());
    let mut nimbus = CoreApp::with_vaults(
        PathBuf::from("/nonexistent/nimbus-tui-tests/session.toml"),
        [src, dst],
    )
    .unwrap();
    nimbus.select("dst".into()).unwrap();
    let mut app = App::test_with_nimbus(nimbus);
    app.mode = AppMode::Vault("dst".into());
    app.refresh_objects().await;

    app.apply_app_event(AppEvent::Cp {
        path: "src:/big.txt".into(),
        destination: "dst:/".into(),
        vault: None,
    })
    .await;
    wait_paused(&paused).await;
    for index in 0..MAX_QUEUED_JOBS {
        let operation = app
            .nimbus
            .plan_mkdir(format!("/q{index}"), Some("dst".into()))
            .unwrap();
        assert!(app.enqueue_operations(vec![operation], None));
    }
    assert_eq!(app.jobs.waiting(), MAX_QUEUED_JOBS);

    app.marked.insert("keep1.txt".into());
    app.marked.insert("keep2.txt".into());
    app.confirm_delete();
    app.handle_key_confirm(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char('y'),
        crossterm::event::KeyModifiers::NONE,
    ))
    .await;

    assert!(
        app.status
            .as_deref()
            .unwrap_or_default()
            .contains("queue is full"),
        "{:?}",
        app.status
    );
    assert!(dst_root.path().join("keep1.txt").exists());
    assert!(dst_root.path().join("keep2.txt").exists());
    assert!(app.marked.contains("keep1.txt"));
    assert!(app.marked.contains("keep2.txt"));
    assert_eq!(app.jobs.waiting(), MAX_QUEUED_JOBS);

    release.notify_one();
    pump_until_idle(&mut app).await;
    assert!(dst_root.path().join("keep1.txt").exists());
    assert!(dst_root.path().join("keep2.txt").exists());
}
