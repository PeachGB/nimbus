use super::*;
use crate::{
    app::{App, is_stale_registration},
    progress::{CancelToken, Cancelled, Progress, TransferEvent},
    session_manager::SessionManager,
};
use bytes::Bytes;
use futures::{StreamExt, stream};
use nimbus_vault::{
    VaultResult,
    config::{OriginConfig, VaultConfig},
    error::VaultError,
    object::{Object, ObjectId},
    origin::{ByteStream, Origin, fs::OriginFileSystem},
    vault::Vault,
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Notify, mpsc};

fn fs_vault(name: &str, root: PathBuf) -> Vault {
    let origin = OriginFileSystem::new(root);
    Vault::from_parts(name.to_string(), Arc::new(origin), ObjectId::from("")).unwrap()
}

fn app_with(vaults: Vec<Vault>) -> App {
    App::with_vaults(
        PathBuf::from("/nonexistent/nimbus-queue-tests/session.toml"),
        vaults,
    )
    .unwrap()
}

/// An fs origin whose `fetch` yields the first half of the file, pauses until `release`, then
/// yields the second half. Lets a test cancel a transfer between stream chunks at a known point.
struct GatedOrigin {
    inner: OriginFileSystem,
    root: PathBuf,
    paused: Arc<Notify>,
    release: Arc<Notify>,
    fetches: Arc<AtomicUsize>,
}

impl GatedOrigin {
    fn new(root: PathBuf, paused: Arc<Notify>, release: Arc<Notify>) -> Self {
        GatedOrigin {
            inner: OriginFileSystem::new(root.clone()),
            root,
            paused,
            release,
            fetches: Arc::new(AtomicUsize::new(0)),
        }
    }
}

#[async_trait::async_trait]
impl Origin for GatedOrigin {
    async fn fetch(&self, id: &ObjectId) -> VaultResult<ByteStream> {
        self.fetches.fetch_add(1, Ordering::SeqCst);
        let relative = id.as_str().trim_start_matches('/').trim_end_matches('/');
        let path = if relative.is_empty() {
            self.root.clone()
        } else {
            self.root.join(relative)
        };
        let bytes = std::fs::read(&path).map_err(|_| VaultError::NotFound(id.to_string()))?;
        if bytes.len() < 2 {
            let bytes = Bytes::from(bytes);
            return Ok(Box::pin(stream::once(async move { Ok(bytes) })));
        }
        let split = bytes.len() / 2;
        let first = Bytes::copy_from_slice(&bytes[..split]);
        let second = Bytes::copy_from_slice(&bytes[split..]);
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

/// The same fs origin with no native rename, so `rename` takes its copy-then-delete fallback.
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

/// An fs origin that drains a payload completely, pauses, and only then commits it to disk.
/// Lets a test cancel a copy/move/rename while the final send/commit is in flight.
struct CommitPausedOrigin {
    inner: OriginFileSystem,
    paused: Arc<Notify>,
    release: Arc<Notify>,
}

impl CommitPausedOrigin {
    fn new(root: PathBuf, paused: Arc<Notify>, release: Arc<Notify>) -> Self {
        CommitPausedOrigin {
            inner: OriginFileSystem::new(root),
            paused,
            release,
        }
    }
}

#[async_trait::async_trait]
impl Origin for CommitPausedOrigin {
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

    async fn send(&self, object: &Object, mut payload: ByteStream) -> VaultResult<()> {
        let mut bytes = Vec::new();
        while let Some(chunk) = payload.next().await {
            bytes.extend_from_slice(&chunk?);
        }
        self.paused.notify_one();
        self.release.notified().await;
        let payload = Box::pin(stream::once(async move { Ok(Bytes::from(bytes)) }));
        self.inner.send(object, payload).await
    }

    async fn delete(&self, id: &ObjectId) -> VaultResult<()> {
        self.inner.delete(id).await
    }
}

fn queue_for(app: &App) -> (JobQueue, JobEvents) {
    JobQueue::new(app.handle())
}

fn bound(app: &App, name: &str) -> VaultRef {
    app.handle().bind(name).unwrap()
}

async fn next_event(events: &mut JobEvents) -> JobEvent {
    match tokio::time::timeout(Duration::from_secs(10), events.recv()).await {
        Ok(Some(event)) => event,
        Ok(None) => panic!("job event channel closed"),
        Err(_) => panic!("timed out waiting for a job event"),
    }
}

async fn wait_finished(events: &mut JobEvents, id: JobId) -> JobSnapshot {
    loop {
        match next_event(events).await {
            JobEvent::Progress { .. } => {}
            JobEvent::Finished {
                id: finished_id,
                snapshot,
            } => {
                assert_eq!(finished_id, id, "another job finished first");
                return snapshot;
            }
        }
    }
}

async fn wait_paused(paused: &Notify) {
    tokio::time::timeout(Duration::from_secs(10), paused.notified())
        .await
        .expect("the gated fetch never paused");
}

fn assert_cancelled(snapshot: &JobSnapshot) {
    assert_eq!(snapshot.state, JobState::Cancelled, "{snapshot:?}");
    assert_eq!(
        snapshot.outcome,
        Some(JobOutcome::Cancelled),
        "{snapshot:?}"
    );
}

// --- progress aggregation ---

#[test]
fn job_progress_uses_bytes_when_sizes_are_known_and_files_when_they_are_not() {
    let mut known = JobProgress::for_operations(1);
    assert_eq!(known.fraction(), None, "nothing announced yet");
    known.apply(TransferEvent::Total {
        files: 2,
        bytes: Some(10),
    });
    known.apply(TransferEvent::File {
        path: PathBuf::from("docs/a.txt"),
        size: Some(5),
    });
    assert_eq!(known.current_file, Some(PathBuf::from("docs/a.txt")));
    assert_eq!(known.current_file_size, Some(5));
    known.apply(TransferEvent::Bytes(5));
    assert_eq!(known.bytes_done, 5);
    assert_eq!(known.current_file_bytes, 5);
    assert_eq!(known.fraction(), Some(0.5));

    known.apply(TransferEvent::File {
        path: PathBuf::from("docs/b.txt"),
        size: Some(5),
    });
    assert_eq!(
        known.files_done, 1,
        "the first file finished when the second began"
    );
    assert_eq!(known.current_file_bytes, 0);
    known.apply(TransferEvent::Bytes(2));
    assert_eq!(known.fraction(), Some(0.7));
    known.apply(TransferEvent::Bytes(3));
    known.finish_operation();
    assert_eq!(known.files_done, 2);
    assert_eq!(known.bytes_done, 10);
    assert_eq!(known.current_file, None);
    assert_eq!(known.fraction(), Some(1.0));

    let mut unknown = JobProgress::for_operations(1);
    unknown.apply(TransferEvent::Total {
        files: 2,
        bytes: None,
    });
    unknown.apply(TransferEvent::File {
        path: PathBuf::from("a.bin"),
        size: None,
    });
    unknown.apply(TransferEvent::Bytes(3));
    assert_eq!(unknown.total_bytes, None);
    assert_eq!(unknown.bytes_done, 3);
    assert_eq!(unknown.fraction(), Some(0.0));
    unknown.apply(TransferEvent::File {
        path: PathBuf::from("b.bin"),
        size: None,
    });
    assert_eq!(unknown.fraction(), Some(0.5));
    unknown.apply(TransferEvent::Bytes(1));
    unknown.finish_operation();
    assert_eq!(unknown.files_done, 2);
    assert_eq!(unknown.fraction(), Some(1.0));
}

#[test]
fn batch_progress_combines_finished_operations_with_the_running_one() {
    let mut progress = JobProgress::for_operations(2);
    assert_eq!(progress.fraction(), Some(0.0));
    progress.apply(TransferEvent::Total {
        files: 1,
        bytes: Some(10),
    });
    progress.apply(TransferEvent::File {
        path: PathBuf::from("a"),
        size: Some(10),
    });
    progress.apply(TransferEvent::Bytes(10));
    assert_eq!(progress.fraction(), Some(0.5));
    progress.finish_operation();
    assert_eq!(progress.fraction(), Some(0.5));
    progress.begin_operation();
    progress.apply(TransferEvent::Total {
        files: 1,
        bytes: Some(4),
    });
    progress.apply(TransferEvent::File {
        path: PathBuf::from("b"),
        size: Some(4),
    });
    progress.apply(TransferEvent::Bytes(2));
    assert_eq!(progress.fraction(), Some(0.75));
    progress.finish_operation();
    assert_eq!(progress.fraction(), Some(1.0));
}

// --- ordering, progress and errors ---

#[tokio::test]
async fn submitted_jobs_run_one_at_a_time_in_fifo_order() {
    let src_root = tempfile::tempdir().unwrap();
    let dst_root = tempfile::tempdir().unwrap();
    std::fs::write(src_root.path().join("big.txt"), b"data").unwrap();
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
    let dst = fs_vault("dst", dst_root.path().to_path_buf());
    let app = app_with(vec![src, dst]);
    let (queue, mut events) = queue_for(&app);

    let first = queue
        .submit(JobOperation::Copy {
            source_vault: bound(&app, "src"),
            source: PathBuf::from("/big.txt"),
            dest_vault: bound(&app, "dst"),
            dest: PathBuf::from("/"),
            force: false,
        })
        .unwrap();
    let second = queue
        .submit(JobOperation::Copy {
            source_vault: bound(&app, "dst"),
            source: PathBuf::from("/big.txt"),
            dest_vault: bound(&app, "dst"),
            dest: PathBuf::from("/copy.txt"),
            force: false,
        })
        .unwrap();
    let third = queue
        .submit(JobOperation::Move {
            source_vault: bound(&app, "dst"),
            source: PathBuf::from("/copy.txt"),
            dest_vault: bound(&app, "dst"),
            dest: PathBuf::from("/moved.txt"),
            force: false,
        })
        .unwrap();
    assert_eq!(queue.waiting(), 2);
    assert_eq!(queue.running().map(|job| job.id), Some(first));

    wait_paused(&paused).await;
    assert!(!dst_root.path().join("copy.txt").exists());

    release.notify_one();
    let mut finished = Vec::new();
    while finished.len() < 3 {
        if let JobEvent::Finished { snapshot, .. } = next_event(&mut events).await {
            finished.push(snapshot);
        }
    }
    let ids: Vec<_> = finished.iter().map(|job| job.id).collect();
    assert_eq!(
        ids,
        [first, second, third],
        "finished out of order: {finished:?}"
    );
    let verbs: Vec<_> = finished
        .iter()
        .map(|job| match job.outcome.as_ref().unwrap() {
            JobOutcome::Succeeded { verb, .. } => verb.as_str(),
            other => panic!("job failed: {other:?}"),
        })
        .collect();
    assert_eq!(verbs, ["copied", "copied", "moved"]);
    assert_eq!(
        std::fs::read(dst_root.path().join("big.txt")).unwrap(),
        b"data"
    );
    assert_eq!(
        std::fs::read(dst_root.path().join("moved.txt")).unwrap(),
        b"data"
    );
    assert!(!dst_root.path().join("copy.txt").exists());
    assert_eq!(queue.waiting(), 0);
    assert_eq!(queue.running(), None);
}

#[tokio::test]
async fn copy_reports_aggregated_progress_and_finishes_with_totals() {
    let src_root = tempfile::tempdir().unwrap();
    let dst_root = tempfile::tempdir().unwrap();
    std::fs::write(src_root.path().join("a.txt"), b"alpha").unwrap();
    std::fs::write(src_root.path().join("b.txt"), b"bravo-bravo").unwrap();
    let src = fs_vault("src", src_root.path().to_path_buf());
    let dst = fs_vault("dst", dst_root.path().to_path_buf());
    let app = app_with(vec![src, dst]);
    let (queue, mut events) = queue_for(&app);

    let id = queue
        .submit(JobOperation::Copy {
            source_vault: bound(&app, "src"),
            source: PathBuf::from("/"),
            dest_vault: bound(&app, "dst"),
            dest: PathBuf::from("/target"),
            force: false,
        })
        .unwrap();
    let mut saw_total = false;
    let mut saw_file = false;
    let snapshot = loop {
        match next_event(&mut events).await {
            JobEvent::Progress { progress, .. } => {
                if progress.total_files == Some(2) {
                    saw_total = true;
                }
                if progress.current_file.is_some() {
                    saw_file = true;
                }
            }
            JobEvent::Finished { id: got, snapshot } => {
                assert_eq!(got, id);
                break snapshot;
            }
        }
    };
    assert!(saw_total, "no progress carried the total");
    assert!(saw_file, "no progress named the file being copied");
    assert_eq!(snapshot.state, JobState::Succeeded, "{snapshot:?}");
    let progress = &snapshot.progress;
    assert_eq!(progress.operations_total, 1);
    assert_eq!(progress.operations_done, 1);
    assert_eq!(progress.total_files, Some(2));
    assert_eq!(progress.total_bytes, Some(16));
    assert_eq!(progress.files_done, 2);
    assert_eq!(progress.bytes_done, 16);
    assert_eq!(progress.current_file, None);
    assert_eq!(progress.fraction(), Some(1.0));
}

#[tokio::test]
async fn a_batch_stops_at_the_first_failure_and_the_next_job_still_runs() {
    let root = tempfile::tempdir().unwrap();
    let vault = fs_vault("v1", root.path().to_path_buf());
    let app = app_with(vec![vault]);
    let (queue, mut events) = queue_for(&app);

    let id = queue
        .submit_batch(vec![
            JobOperation::Mkdir {
                vault: bound(&app, "v1"),
                path: PathBuf::from("/a"),
            },
            JobOperation::Mkdir {
                vault: bound(&app, "v1"),
                path: PathBuf::from("/a"),
            },
            JobOperation::Mkdir {
                vault: bound(&app, "v1"),
                path: PathBuf::from("/b"),
            },
        ])
        .unwrap();
    let snapshot = wait_finished(&mut events, id).await;
    assert_eq!(snapshot.state, JobState::Failed, "{snapshot:?}");
    match snapshot.outcome.unwrap() {
        JobOutcome::Failed { error } => {
            assert!(error.contains("already exists"), "{error}");
            assert!(!error.contains("transfer cancelled"), "{error}");
        }
        other => panic!("expected a failure, got {other:?}"),
    }
    assert!(root.path().join("a").is_dir());
    assert!(
        !root.path().join("b").exists(),
        "operations after a failure must not run"
    );

    let next = queue
        .submit(JobOperation::Mkdir {
            vault: bound(&app, "v1"),
            path: PathBuf::from("/c"),
        })
        .unwrap();
    let snapshot = wait_finished(&mut events, next).await;
    assert_eq!(snapshot.state, JobState::Succeeded);
    assert!(root.path().join("c").is_dir());
    assert_eq!(queue.cancel(next).await, CancelOutcome::NotActive);
}

// --- cancellation ---

#[tokio::test]
async fn cancelling_a_queued_job_removes_it_before_it_runs() {
    let src_root = tempfile::tempdir().unwrap();
    let dst_root = tempfile::tempdir().unwrap();
    std::fs::write(src_root.path().join("big.txt"), b"data").unwrap();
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
    let dst = fs_vault("dst", dst_root.path().to_path_buf());
    let app = app_with(vec![src, dst]);
    let (queue, mut events) = queue_for(&app);

    let running = queue
        .submit(JobOperation::Copy {
            source_vault: bound(&app, "src"),
            source: PathBuf::from("/big.txt"),
            dest_vault: bound(&app, "dst"),
            dest: PathBuf::from("/"),
            force: false,
        })
        .unwrap();
    let queued = queue
        .submit(JobOperation::Mkdir {
            vault: bound(&app, "dst"),
            path: PathBuf::from("/never"),
        })
        .unwrap();
    wait_paused(&paused).await;
    assert_eq!(queue.cancel(queued).await, CancelOutcome::Queued);
    assert_eq!(queue.waiting(), 0);

    // The queued job's finish is delivered immediately, before the running job is released.
    let cancelled = loop {
        if let JobEvent::Finished { id, snapshot } = next_event(&mut events).await
            && id == queued
        {
            break snapshot;
        }
    };
    assert_cancelled(&cancelled);

    release.notify_one();
    let done = wait_finished(&mut events, running).await;
    assert_eq!(done.state, JobState::Succeeded, "{done:?}");
    assert!(dst_root.path().join("big.txt").is_file());
    assert!(!dst_root.path().join("never").exists());
    let history = queue.history();
    assert_eq!(history.len(), 2);
    let cancelled_record = history
        .iter()
        .find(|job| job.id == queued)
        .expect("the cancelled queued job is in the history");
    assert_cancelled(cancelled_record);
    assert!(
        history
            .iter()
            .any(|job| job.id == running && job.state == JobState::Succeeded)
    );
}

#[tokio::test]
async fn cancelling_a_running_copy_mid_stream_cleans_up_and_reports_cancelled() {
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
    let dst = fs_vault("dst", dst_root.path().to_path_buf());
    let app = app_with(vec![src, dst]);
    let (queue, mut events) = queue_for(&app);

    let id = queue
        .submit(JobOperation::Copy {
            source_vault: bound(&app, "src"),
            source: PathBuf::from("/big.txt"),
            dest_vault: bound(&app, "dst"),
            dest: PathBuf::from("/"),
            force: false,
        })
        .unwrap();
    wait_paused(&paused).await;
    assert_eq!(queue.cancel(id).await, CancelOutcome::Running);
    let running = queue.running().expect("still stopping its current step");
    assert!(running.cancel_requested, "{running:?}");

    release.notify_one();
    let snapshot = wait_finished(&mut events, id).await;
    assert_cancelled(&snapshot);
    assert!(
        !dst_root.path().join("big.txt").exists(),
        "partial copy left behind"
    );
    assert_eq!(
        std::fs::read(src_root.path().join("big.txt")).unwrap(),
        b"abcdefgh"
    );
    assert_eq!(queue.running(), None);
}

#[tokio::test]
async fn cancelling_a_running_move_mid_stream_keeps_the_source() {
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
    let dst = fs_vault("dst", dst_root.path().to_path_buf());
    let app = app_with(vec![src, dst]);
    let (queue, mut events) = queue_for(&app);

    let id = queue
        .submit(JobOperation::Move {
            source_vault: bound(&app, "src"),
            source: PathBuf::from("/big.txt"),
            dest_vault: bound(&app, "dst"),
            dest: PathBuf::from("/"),
            force: false,
        })
        .unwrap();
    wait_paused(&paused).await;
    assert_eq!(queue.cancel(id).await, CancelOutcome::Running);
    release.notify_one();
    let snapshot = wait_finished(&mut events, id).await;
    assert_cancelled(&snapshot);
    assert!(
        !dst_root.path().join("big.txt").exists(),
        "partial move left behind"
    );
    assert_eq!(
        std::fs::read(src_root.path().join("big.txt")).unwrap(),
        b"abcdefgh"
    );
}

#[tokio::test]
async fn cancel_waiting_removes_all_queued_jobs_and_queues_nothing_new() {
    let src_root = tempfile::tempdir().unwrap();
    let dst_root = tempfile::tempdir().unwrap();
    std::fs::write(src_root.path().join("big.txt"), b"data").unwrap();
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
    let dst = fs_vault("dst", dst_root.path().to_path_buf());
    let app = app_with(vec![src, dst]);
    let (queue, mut events) = queue_for(&app);

    let running = queue
        .submit(JobOperation::Copy {
            source_vault: bound(&app, "src"),
            source: PathBuf::from("/big.txt"),
            dest_vault: bound(&app, "dst"),
            dest: PathBuf::from("/"),
            force: false,
        })
        .unwrap();
    let mut queued = Vec::new();
    for index in 0..3 {
        queued.push(
            queue
                .submit(JobOperation::Mkdir {
                    vault: bound(&app, "dst"),
                    path: PathBuf::from(format!("/q{index}")),
                })
                .unwrap(),
        );
    }
    wait_paused(&paused).await;
    assert_eq!(queue.cancel_waiting().await, queued);
    assert_eq!(queue.waiting(), 0);

    release.notify_one();
    let snapshot = loop {
        match next_event(&mut events).await {
            JobEvent::Finished { id, snapshot } if id == running => break snapshot,
            _ => {}
        }
    };
    assert_eq!(snapshot.state, JobState::Succeeded, "{snapshot:?}");
    for index in 0..3 {
        assert!(!dst_root.path().join(format!("q{index}")).exists());
    }
    let history = queue.history();
    assert_eq!(history.len(), 4);
    assert_eq!(
        history
            .iter()
            .filter(|job| job.state == JobState::Cancelled)
            .count(),
        3
    );
}

// --- queue and history limits ---

#[tokio::test]
async fn a_full_waiting_queue_rejects_new_jobs_without_disturbing_it() {
    let src_root = tempfile::tempdir().unwrap();
    let dst_root = tempfile::tempdir().unwrap();
    std::fs::write(src_root.path().join("big.txt"), b"data").unwrap();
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
    let dst = fs_vault("dst", dst_root.path().to_path_buf());
    let app = app_with(vec![src, dst]);
    let (queue, mut events) = queue_for(&app);

    let running = queue
        .submit(JobOperation::Copy {
            source_vault: bound(&app, "src"),
            source: PathBuf::from("/big.txt"),
            dest_vault: bound(&app, "dst"),
            dest: PathBuf::from("/"),
            force: false,
        })
        .unwrap();
    wait_paused(&paused).await;
    for index in 0..MAX_QUEUED_JOBS {
        queue
            .submit(JobOperation::Mkdir {
                vault: bound(&app, "dst"),
                path: PathBuf::from(format!("/q{index}")),
            })
            .unwrap();
    }
    assert_eq!(queue.waiting(), MAX_QUEUED_JOBS);

    let error = queue
        .submit(JobOperation::Mkdir {
            vault: bound(&app, "dst"),
            path: PathBuf::from("/overflow"),
        })
        .unwrap_err();
    assert!(error.to_string().contains("queue is full"), "{error}");
    assert_eq!(queue.waiting(), MAX_QUEUED_JOBS);
    assert_eq!(queue.history().len(), 0);

    release.notify_one();
    let mut finished = Vec::new();
    while finished.len() < MAX_QUEUED_JOBS + 1 {
        if let JobEvent::Finished { snapshot, .. } = next_event(&mut events).await {
            finished.push(snapshot);
        }
    }
    assert_eq!(finished[0].id, running);
    assert!(finished.iter().all(|job| job.state == JobState::Succeeded));
    assert!(!dst_root.path().join("overflow").exists());
    for index in 0..MAX_QUEUED_JOBS {
        assert!(dst_root.path().join(format!("q{index}")).is_dir());
    }
}

#[tokio::test]
async fn finished_history_is_bounded() {
    let root = tempfile::tempdir().unwrap();
    let vault = fs_vault("v1", root.path().to_path_buf());
    let app = app_with(vec![vault]);
    let (queue, mut events) = queue_for(&app);

    let mut ids = Vec::new();
    for index in 0..MAX_FINISHED_JOBS + 5 {
        let id = queue
            .submit(JobOperation::Mkdir {
                vault: bound(&app, "v1"),
                path: PathBuf::from(format!("/d{index}")),
            })
            .unwrap();
        let snapshot = wait_finished(&mut events, id).await;
        assert_eq!(snapshot.state, JobState::Succeeded);
        ids.push(id);
    }
    let history = queue.history();
    assert_eq!(history.len(), MAX_FINISHED_JOBS);
    for old in &ids[..5] {
        assert!(
            !history.iter().any(|job| job.id == *old),
            "old job {old:?} kept"
        );
    }
    assert_eq!(history.last().map(|job| job.id), ids.last().copied());
}

// --- accepting the last chunk before commit is still cancellable ---

#[tokio::test]
async fn cancelling_a_move_while_the_final_send_commits_keeps_the_source_and_cleans_up() {
    let src_root = tempfile::tempdir().unwrap();
    let dst_root = tempfile::tempdir().unwrap();
    std::fs::write(src_root.path().join("big.txt"), b"abcdefgh").unwrap();
    let paused = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let src = fs_vault("src", src_root.path().to_path_buf());
    let dst = Vault::from_parts(
        "dst".to_string(),
        Arc::new(CommitPausedOrigin::new(
            dst_root.path().to_path_buf(),
            paused.clone(),
            release.clone(),
        )),
        ObjectId::from(""),
    )
    .unwrap();
    let app = app_with(vec![src, dst]);
    let (queue, mut events) = queue_for(&app);

    let id = queue
        .submit(JobOperation::Move {
            source_vault: bound(&app, "src"),
            source: PathBuf::from("/big.txt"),
            dest_vault: bound(&app, "dst"),
            dest: PathBuf::from("/"),
            force: false,
        })
        .unwrap();
    wait_paused(&paused).await;
    assert_eq!(queue.cancel(id).await, CancelOutcome::Running);
    release.notify_one();
    let snapshot = wait_finished(&mut events, id).await;
    assert_cancelled(&snapshot);
    assert!(
        !dst_root.path().join("big.txt").exists(),
        "the committed destination must be removed when the move was cancelled"
    );
    assert_eq!(
        std::fs::read(src_root.path().join("big.txt")).unwrap(),
        b"abcdefgh",
        "the move source must stay intact"
    );
}

#[tokio::test]
async fn cancelling_a_rename_while_the_fallback_copy_commits_keeps_the_source() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("big.txt"), b"abcdefgh").unwrap();
    let paused = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let vault = Vault::from_parts(
        "v1".to_string(),
        Arc::new(CommitPausedOrigin::new(
            root.path().to_path_buf(),
            paused.clone(),
            release.clone(),
        )),
        ObjectId::from(""),
    )
    .unwrap();
    let app = app_with(vec![vault]);
    let (queue, mut events) = queue_for(&app);

    let id = queue
        .submit(JobOperation::Rename {
            vault: bound(&app, "v1"),
            path: PathBuf::from("/big.txt"),
            new_name: "renamed.txt".into(),
        })
        .unwrap();
    wait_paused(&paused).await;
    assert_eq!(queue.cancel(id).await, CancelOutcome::Running);
    release.notify_one();
    let snapshot = wait_finished(&mut events, id).await;
    assert_cancelled(&snapshot);
    assert!(!root.path().join("renamed.txt").exists());
    assert_eq!(
        std::fs::read(root.path().join("big.txt")).unwrap(),
        b"abcdefgh"
    );
}

#[tokio::test]
async fn cancelling_an_upload_while_final_commit_is_in_flight_cleans_up() {
    let dst_root = tempfile::tempdir().unwrap();
    let paused = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let dst = Vault::from_parts(
        "v1".to_string(),
        Arc::new(CommitPausedOrigin::new(
            dst_root.path().to_path_buf(),
            paused.clone(),
            release.clone(),
        )),
        ObjectId::from(""),
    )
    .unwrap();
    let app = app_with(vec![dst]);
    let local_dir = tempfile::tempdir().unwrap();
    let local_file = local_dir.path().join("big.bin");
    std::fs::write(&local_file, b"payload").unwrap();
    let token = CancelToken::new();
    let progress = Progress::new(|_| {}).with_cancel(token.clone());
    let handle = app.handle();
    let vault = handle.bind("v1").unwrap();
    let upload = tokio::spawn(async move {
        handle
            .upload(
                &local_file,
                &vault,
                Path::new("/"),
                None,
                false,
                Some(&progress),
            )
            .await
    });
    wait_paused(&paused).await;
    token.cancel();
    release.notify_one();
    let error = upload.await.unwrap().unwrap_err();
    assert!(error.downcast_ref::<Cancelled>().is_some(), "{error}");
    assert!(!dst_root.path().join("big.bin").exists());
}

// --- write-gate waiters check cancellation after the gate opens ---

#[tokio::test]
async fn write_gate_waiters_stop_when_cancelled_while_waiting_for_the_gate() {
    let dir = tempfile::tempdir().unwrap();
    let local_root = dir.path().join("local");
    let remote_root = dir.path().join("remote");
    std::fs::create_dir_all(&local_root).unwrap();
    std::fs::create_dir_all(&remote_root).unwrap();
    std::fs::write(local_root.join("a.txt"), b"local").unwrap();
    std::fs::write(remote_root.join("r.txt"), b"remote").unwrap();
    let app = app_with(vec![
        fs_vault("LOCAL", local_root.clone()),
        fs_vault("v1", remote_root.clone()),
    ]);
    let (queue, mut events) = queue_for(&app);
    let handle = app.handle();

    let gate = handle.lock_writes().await;
    let push = queue
        .submit(JobOperation::Push {
            vault: bound(&app, "v1"),
            local: bound(&app, "LOCAL"),
            force: false,
        })
        .unwrap();
    assert_eq!(queue.cancel(push).await, CancelOutcome::Running);
    drop(gate);
    assert_eq!(
        wait_finished(&mut events, push).await.state,
        JobState::Cancelled
    );

    let gate = handle.lock_writes().await;
    let pull = queue
        .submit(JobOperation::Pull {
            vault: bound(&app, "v1"),
            local: bound(&app, "LOCAL"),
            force: false,
        })
        .unwrap();
    assert_eq!(queue.cancel(pull).await, CancelOutcome::Running);
    drop(gate);
    assert_eq!(
        wait_finished(&mut events, pull).await.state,
        JobState::Cancelled
    );

    let gate = handle.lock_writes().await;
    let mkdir = queue
        .submit(JobOperation::Mkdir {
            vault: bound(&app, "v1"),
            path: PathBuf::from("/newdir"),
        })
        .unwrap();
    assert_eq!(queue.cancel(mkdir).await, CancelOutcome::Running);
    drop(gate);
    assert_eq!(
        wait_finished(&mut events, mkdir).await.state,
        JobState::Cancelled
    );

    assert!(
        !remote_root.join("a.txt").exists(),
        "cancelled push copied data"
    );
    assert!(
        !local_root.join("r.txt").exists(),
        "cancelled pull copied data"
    );
    assert!(!remote_root.join("newdir").exists(), "cancelled mkdir ran");
}

// --- full event channel: queued cancellation waits for room and keeps order ---

#[tokio::test]
async fn queued_cancellation_waits_for_channel_room_without_losing_order() {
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
    let dst = fs_vault("dst", dst_root.path().to_path_buf());
    let app = app_with(vec![src, dst]);
    let (queue, mut events) = queue_for(&app);

    let running = queue
        .submit(JobOperation::Copy {
            source_vault: bound(&app, "src"),
            source: PathBuf::from("/big.txt"),
            dest_vault: bound(&app, "dst"),
            dest: PathBuf::from("/"),
            force: false,
        })
        .unwrap();
    let queued = queue
        .submit(JobOperation::Mkdir {
            vault: bound(&app, "dst"),
            path: PathBuf::from("/never"),
        })
        .unwrap();
    wait_paused(&paused).await;
    while events.try_recv().is_ok() {}

    let mut filled = 0;
    loop {
        match queue.inner.events.try_send(JobEvent::Progress {
            id: JobId(999),
            progress: JobProgress::default(),
            cancel_requested: false,
        }) {
            Ok(()) => filled += 1,
            Err(mpsc::error::TrySendError::Full(_)) => break,
            Err(mpsc::error::TrySendError::Closed(_)) => panic!("event channel closed"),
        }
    }
    assert_eq!(filled, EVENT_CHANNEL_CAPACITY);

    let cancel_queue = queue.clone();
    let cancel_task = tokio::spawn(async move { cancel_queue.cancel(queued).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !cancel_task.is_finished(),
        "a queued cancel must wait for room rather than lose its Finished event"
    );
    assert_eq!(queue.waiting(), 0);

    for _ in 0..filled {
        let event = next_event(&mut events).await;
        assert!(
            matches!(event, JobEvent::Progress { id, .. } if id == JobId(999)),
            "unexpected event before the pre-filled progress: {event:?}"
        );
    }
    assert_eq!(cancel_task.await.unwrap(), CancelOutcome::Queued);
    let finished = next_event(&mut events).await;
    match finished {
        JobEvent::Finished { id, snapshot } => {
            assert_eq!(id, queued);
            assert_cancelled(&snapshot);
        }
        other => panic!("expected the queued Finished, got {other:?}"),
    }

    release.notify_one();
    let snapshot = loop {
        match next_event(&mut events).await {
            JobEvent::Finished { id, snapshot } if id == running => break snapshot,
            _ => {}
        }
    };
    assert_eq!(snapshot.state, JobState::Succeeded);
    assert!(!dst_root.path().join("never").exists());
}

// --- session capture, put/get boundaries ---

#[tokio::test]
async fn session_paths_are_captured_when_planned_and_do_not_follow_navigation() {
    let here_root = tempfile::tempdir().unwrap();
    let other_root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(here_root.path().join("docs")).unwrap();
    std::fs::write(here_root.path().join("docs/a.txt"), b"a").unwrap();

    let src_root = tempfile::tempdir().unwrap();
    let dst_root = tempfile::tempdir().unwrap();
    std::fs::write(src_root.path().join("gate.txt"), b"gate").unwrap();
    let paused = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let gated = Vault::from_parts(
        "gated".to_string(),
        Arc::new(GatedOrigin::new(
            src_root.path().to_path_buf(),
            paused.clone(),
            release.clone(),
        )),
        ObjectId::from(""),
    )
    .unwrap();
    let here = fs_vault("here", here_root.path().to_path_buf());
    let other = fs_vault("other", other_root.path().to_path_buf());
    let dst = fs_vault("dst", dst_root.path().to_path_buf());
    let mut app = app_with(vec![gated, here, other, dst]);
    let (queue, mut events) = queue_for(&app);

    // Occupy the queue with a gated copy, then plan relative operations in here:/docs.
    let blocker = queue
        .submit(JobOperation::Copy {
            source_vault: bound(&app, "gated"),
            source: PathBuf::from("/gate.txt"),
            dest_vault: bound(&app, "dst"),
            dest: PathBuf::from("/"),
            force: false,
        })
        .unwrap();
    wait_paused(&paused).await;

    app.select("here".into()).unwrap();
    app.cd(Some("docs".into())).await.unwrap();
    let mkdir = app.plan_mkdir("new".into(), None).unwrap();
    let copy = app
        .plan_cp("a.txt".into(), "copy.txt".into(), None, false)
        .unwrap();
    let mkdir_id = queue.submit(mkdir).unwrap();
    let copy_id = queue.submit(copy).unwrap();

    // Navigation after planning, while both jobs are still queued, must not retarget them.
    app.select("other".into()).unwrap();
    app.cd(Some("/".into())).await.unwrap();

    release.notify_one();
    let mut snapshots = HashMap::new();
    while snapshots.len() < 3 {
        if let JobEvent::Finished { id, snapshot } = next_event(&mut events).await {
            snapshots.insert(id, snapshot);
        }
    }
    assert_eq!(snapshots[&blocker].state, JobState::Succeeded);
    assert_eq!(snapshots[&mkdir_id].state, JobState::Succeeded);
    assert_eq!(snapshots[&copy_id].state, JobState::Succeeded);
    assert!(here_root.path().join("docs/new").is_dir());
    assert_eq!(
        std::fs::read(here_root.path().join("docs/copy.txt")).unwrap(),
        b"a"
    );
    assert!(!other_root.path().join("docs/new").exists());
    assert!(!other_root.path().join("new").exists());
    assert!(!other_root.path().join("copy.txt").exists());
}

fn session_with_vault(
    dir: &Path,
    name: &str,
) -> (Arc<crate::session_manager::UserSession>, PathBuf) {
    let root = dir.join(format!("{name}-data"));
    std::fs::create_dir_all(&root).unwrap();
    let config = dir.join(format!("{name}.toml"));
    VaultConfig::new(
        name.to_string(),
        ObjectId::default(),
        OriginConfig::Fs { root: root.clone() },
    )
    .save_new(&config)
    .unwrap();
    let manager = SessionManager::new(dir.join("users"));
    let session = manager.session("alice", &[config]).unwrap();
    (session, root)
}

#[tokio::test]
async fn put_and_get_keep_the_local_root_boundary_and_target_the_captured_vault() {
    let dir = tempfile::tempdir().unwrap();
    let (session, remote_root) = session_with_vault(dir.path(), "notes");
    std::fs::write(remote_root.join("remote.txt"), b"remote").unwrap();
    std::fs::write(session.local_root().join("inside.txt"), b"local").unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.txt"), b"secret").unwrap();

    let put = {
        let mut app = session.lock().await;
        app.select("notes".into()).unwrap();
        assert!(
            app.plan_put(
                outside
                    .path()
                    .join("secret.txt")
                    .to_string_lossy()
                    .into_owned(),
                Some("notes".into()),
                None,
                false,
            )
            .is_err(),
            "a path outside LOCAL's root must be refused when planned"
        );
        assert!(
            app.plan_get(
                "remote.txt".into(),
                Some("notes".into()),
                Some(outside.path().to_string_lossy().into_owned()),
                false,
            )
            .is_err(),
            "get's destination must stay inside LOCAL's root"
        );
        app.plan_put(
            session
                .local_root()
                .join("inside.txt")
                .to_string_lossy()
                .into_owned(),
            Some("notes".into()),
            None,
            false,
        )
        .unwrap()
    };
    let get = {
        let app = session.lock().await;
        app.plan_get("remote.txt".into(), Some("notes".into()), None, false)
            .unwrap()
    };

    let (queue, mut events) = JobQueue::new(session.handle());
    let put_id = queue.submit(put).unwrap();
    let snapshot = wait_finished(&mut events, put_id).await;
    assert_eq!(snapshot.state, JobState::Succeeded, "{snapshot:?}");
    assert_eq!(snapshot.progress.total_files, Some(1));
    assert_eq!(snapshot.progress.bytes_done, 5);
    assert_eq!(
        std::fs::read(remote_root.join("inside.txt")).unwrap(),
        b"local"
    );

    let get_id = queue.submit(get).unwrap();
    let snapshot = wait_finished(&mut events, get_id).await;
    assert_eq!(snapshot.state, JobState::Succeeded, "{snapshot:?}");
    assert_eq!(
        std::fs::read(session.local_root().join("remote.txt")).unwrap(),
        b"remote"
    );
}

/// Writes a vault config pointing at `root`, creating `root` if needed.
fn write_config(dir: &Path, file: &str, name: &str, root: &Path) -> PathBuf {
    std::fs::create_dir_all(root).unwrap();
    let path = dir.join(file);
    VaultConfig::new(
        name.to_string(),
        ObjectId::default(),
        OriginConfig::Fs {
            root: root.to_path_buf(),
        },
    )
    .save_new(&path)
    .unwrap();
    path
}

fn assert_stale_failure(snapshot: &JobSnapshot) {
    assert_eq!(snapshot.state, JobState::Failed, "{snapshot:?}");
    match &snapshot.outcome {
        Some(JobOutcome::Failed { error }) => {
            assert!(
                error.contains("was forgotten or replaced after this was planned"),
                "{error}"
            );
            assert!(error.contains("nothing was changed"), "{error}");
        }
        other => panic!("expected a stale-registration failure, got {other:?}"),
    }
}

// --- registration bindings: replacing a vault refuses stale plans ---

#[tokio::test]
async fn a_queued_delete_refuses_after_its_vault_is_forgotten_and_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let old_root = dir.path().join("old");
    let new_root = dir.path().join("new");
    std::fs::create_dir_all(&old_root).unwrap();
    std::fs::create_dir_all(&new_root).unwrap();
    std::fs::write(old_root.join("notes"), b"original").unwrap();
    std::fs::write(new_root.join("notes"), b"replacement").unwrap();
    let old_cfg = write_config(dir.path(), "old.toml", "A", &old_root);
    let new_cfg = write_config(dir.path(), "new.toml", "A", &new_root);
    let mut app = App::with_session_file(dir.path().join("session.toml"));
    app.register_vault(old_cfg).unwrap();
    let handle = app.handle();
    let (queue, mut events) = JobQueue::new(handle.clone());
    let gate = handle.lock_writes().await;

    let operation = app.plan_delete("A:/notes".into(), None, false).unwrap();
    let id = queue.submit(operation).unwrap();
    app.forget_vault("A".into()).unwrap();
    app.register_vault(new_cfg).unwrap();
    drop(gate);

    let snapshot = wait_finished(&mut events, id).await;
    assert_stale_failure(&snapshot);
    assert_eq!(
        std::fs::read(new_root.join("notes")).unwrap(),
        b"replacement"
    );
    assert_eq!(std::fs::read(old_root.join("notes")).unwrap(), b"original");
}

async fn queued_transfer_refuses_replaced_source(delete_source: bool) {
    let dir = tempfile::tempdir().unwrap();
    let old_a = dir.path().join("old-a");
    let new_a = dir.path().join("new-a");
    let b_root = dir.path().join("b");
    std::fs::create_dir_all(&old_a).unwrap();
    std::fs::create_dir_all(&new_a).unwrap();
    std::fs::create_dir_all(&b_root).unwrap();
    std::fs::write(old_a.join("doc.txt"), b"original").unwrap();
    std::fs::write(new_a.join("doc.txt"), b"replacement").unwrap();
    let old_cfg = write_config(dir.path(), "old-a.toml", "A", &old_a);
    let new_cfg = write_config(dir.path(), "new-a.toml", "A", &new_a);
    let b_cfg = write_config(dir.path(), "b.toml", "B", &b_root);
    let mut app = App::with_session_file(dir.path().join("session.toml"));
    app.register_vault(old_cfg).unwrap();
    app.register_vault(b_cfg).unwrap();
    let handle = app.handle();
    let (queue, mut events) = JobQueue::new(handle.clone());
    let gate = handle.lock_writes().await;

    let operation = if delete_source {
        app.plan_mv("A:/doc.txt".into(), "B:/doc.txt".into(), None, false)
            .unwrap()
    } else {
        app.plan_cp("A:/doc.txt".into(), "B:/doc.txt".into(), None, false)
            .unwrap()
    };
    let id = queue.submit(operation).unwrap();
    app.forget_vault("A".into()).unwrap();
    app.register_vault(new_cfg).unwrap();
    drop(gate);

    let snapshot = wait_finished(&mut events, id).await;
    assert_stale_failure(&snapshot);
    assert_eq!(
        std::fs::read(new_a.join("doc.txt")).unwrap(),
        b"replacement"
    );
    assert_eq!(std::fs::read(old_a.join("doc.txt")).unwrap(), b"original");
    assert!(
        !b_root.join("doc.txt").exists(),
        "a stale source must not write to the destination (delete_source={delete_source})"
    );
}

#[tokio::test]
async fn queued_copy_and_move_refuse_a_replaced_source_vault() {
    queued_transfer_refuses_replaced_source(false).await;
    queued_transfer_refuses_replaced_source(true).await;
}

async fn queued_transfer_refuses_replaced_destination(delete_source: bool) {
    let dir = tempfile::tempdir().unwrap();
    let old_a = dir.path().join("old-a");
    let new_a = dir.path().join("new-a");
    let b_root = dir.path().join("b");
    std::fs::create_dir_all(&old_a).unwrap();
    std::fs::create_dir_all(&new_a).unwrap();
    std::fs::create_dir_all(&b_root).unwrap();
    std::fs::write(b_root.join("doc.txt"), b"from-b").unwrap();
    let old_cfg = write_config(dir.path(), "old-a.toml", "A", &old_a);
    let new_cfg = write_config(dir.path(), "new-a.toml", "A", &new_a);
    let b_cfg = write_config(dir.path(), "b.toml", "B", &b_root);
    let mut app = App::with_session_file(dir.path().join("session.toml"));
    app.register_vault(old_cfg).unwrap();
    app.register_vault(b_cfg).unwrap();
    let handle = app.handle();
    let (queue, mut events) = JobQueue::new(handle.clone());
    let gate = handle.lock_writes().await;

    let operation = if delete_source {
        app.plan_mv("B:/doc.txt".into(), "A:/doc.txt".into(), None, false)
            .unwrap()
    } else {
        app.plan_cp("B:/doc.txt".into(), "A:/doc.txt".into(), None, false)
            .unwrap()
    };
    let id = queue.submit(operation).unwrap();
    app.forget_vault("A".into()).unwrap();
    app.register_vault(new_cfg).unwrap();
    drop(gate);

    let snapshot = wait_finished(&mut events, id).await;
    assert_stale_failure(&snapshot);
    assert!(
        !new_a.join("doc.txt").exists(),
        "a stale destination must not receive the copy (delete_source={delete_source})"
    );
    assert!(!old_a.join("doc.txt").exists());
    assert_eq!(std::fs::read(b_root.join("doc.txt")).unwrap(), b"from-b");
}

#[tokio::test]
async fn queued_copy_and_move_refuse_a_replaced_destination_vault() {
    queued_transfer_refuses_replaced_destination(false).await;
    queued_transfer_refuses_replaced_destination(true).await;
}

async fn queued_sync_refuses_replaced_peer(push: bool) {
    let dir = tempfile::tempdir().unwrap();
    let local_root = dir.path().join("local");
    let old_peer = dir.path().join("old-peer");
    let new_peer = dir.path().join("new-peer");
    std::fs::create_dir_all(&local_root).unwrap();
    std::fs::create_dir_all(&old_peer).unwrap();
    std::fs::create_dir_all(&new_peer).unwrap();
    std::fs::write(local_root.join("local.txt"), b"local").unwrap();
    std::fs::write(old_peer.join("from-old.txt"), b"old").unwrap();
    std::fs::write(new_peer.join("from-new.txt"), b"new").unwrap();
    let old_cfg = write_config(dir.path(), "old-peer.toml", "peer", &old_peer);
    let new_cfg = write_config(dir.path(), "new-peer.toml", "peer", &new_peer);
    let mut app = App::open_user_session(
        dir.path().join("state/session.toml"),
        local_root.clone(),
        std::slice::from_ref(&old_cfg),
    )
    .unwrap();
    let handle = app.handle();
    let (queue, mut events) = JobQueue::new(handle.clone());
    let gate = handle.lock_writes().await;

    let operation = if push {
        app.plan_push(Some("peer".into()), false).unwrap()
    } else {
        app.plan_pull(Some("peer".into()), false).unwrap()
    };
    let id = queue.submit(operation).unwrap();
    app.forget_vault("peer".into()).unwrap();
    app.register_vault(new_cfg).unwrap();
    drop(gate);

    let snapshot = wait_finished(&mut events, id).await;
    assert_stale_failure(&snapshot);
    assert_eq!(
        std::fs::read(local_root.join("local.txt")).unwrap(),
        b"local"
    );
    assert_eq!(
        std::fs::read(old_peer.join("from-old.txt")).unwrap(),
        b"old"
    );
    assert_eq!(
        std::fs::read(new_peer.join("from-new.txt")).unwrap(),
        b"new"
    );
    assert!(
        !old_peer.join("local.txt").exists(),
        "a stale push must not write to the original peer"
    );
    assert!(
        !new_peer.join("local.txt").exists(),
        "a stale push must not write to the replacement peer"
    );
    assert!(
        !local_root.join("from-old.txt").exists(),
        "a stale pull must not copy from the original peer"
    );
    assert!(
        !local_root.join("from-new.txt").exists(),
        "a stale pull must not copy from the replacement peer"
    );
}

#[tokio::test]
async fn queued_push_and_pull_refuse_a_replaced_peer_vault() {
    queued_sync_refuses_replaced_peer(true).await;
    queued_sync_refuses_replaced_peer(false).await;
}

async fn queued_sync_refuses_replaced_local(push: bool) {
    let dir = tempfile::tempdir().unwrap();
    let local_root = dir.path().join("local");
    let replacement_root = dir.path().join("replacement-local");
    let peer_root = dir.path().join("peer");
    std::fs::create_dir_all(&local_root).unwrap();
    std::fs::create_dir_all(&replacement_root).unwrap();
    std::fs::create_dir_all(&peer_root).unwrap();
    std::fs::write(local_root.join("local.txt"), b"local").unwrap();
    std::fs::write(replacement_root.join("replacement.txt"), b"replacement").unwrap();
    std::fs::write(peer_root.join("peer.txt"), b"peer").unwrap();
    let peer_cfg = write_config(dir.path(), "peer.toml", "peer", &peer_root);
    let local_cfg = write_config(dir.path(), "local.toml", "LOCAL", &replacement_root);
    let mut app = App::open_user_session(
        dir.path().join("state/session.toml"),
        local_root.clone(),
        &[peer_cfg],
    )
    .unwrap();
    let handle = app.handle();
    let (queue, mut events) = JobQueue::new(handle.clone());
    let gate = handle.lock_writes().await;

    let operation = if push {
        app.plan_push(Some("peer".into()), false).unwrap()
    } else {
        app.plan_pull(Some("peer".into()), false).unwrap()
    };
    let id = queue.submit(operation).unwrap();
    // Re-registering LOCAL under its own name replaces the registration without forgetting it.
    app.new_vault(local_cfg).unwrap();
    drop(gate);

    let snapshot = wait_finished(&mut events, id).await;
    assert_stale_failure(&snapshot);
    assert_eq!(
        std::fs::read(local_root.join("local.txt")).unwrap(),
        b"local"
    );
    assert_eq!(
        std::fs::read(replacement_root.join("replacement.txt")).unwrap(),
        b"replacement"
    );
    assert_eq!(std::fs::read(peer_root.join("peer.txt")).unwrap(), b"peer");
    assert!(!peer_root.join("local.txt").exists());
    assert!(!local_root.join("peer.txt").exists());
    assert!(!replacement_root.join("peer.txt").exists());
    assert!(!replacement_root.join("local.txt").exists());
}

#[tokio::test]
async fn queued_push_and_pull_refuse_a_replaced_local_vault() {
    queued_sync_refuses_replaced_local(true).await;
    queued_sync_refuses_replaced_local(false).await;
}

async fn queued_io_refuses_replaced_peer(put: bool) {
    let dir = tempfile::tempdir().unwrap();
    let local_root = dir.path().join("local");
    let old_peer = dir.path().join("old-peer");
    let new_peer = dir.path().join("new-peer");
    std::fs::create_dir_all(&local_root).unwrap();
    std::fs::create_dir_all(&old_peer).unwrap();
    std::fs::create_dir_all(&new_peer).unwrap();
    std::fs::write(local_root.join("local.txt"), b"local").unwrap();
    std::fs::write(old_peer.join("remote.txt"), b"old").unwrap();
    std::fs::write(new_peer.join("remote.txt"), b"new").unwrap();
    let old_cfg = write_config(dir.path(), "old-peer.toml", "peer", &old_peer);
    let new_cfg = write_config(dir.path(), "new-peer.toml", "peer", &new_peer);
    let mut app = App::open_user_session(
        dir.path().join("state/session.toml"),
        local_root.clone(),
        std::slice::from_ref(&old_cfg),
    )
    .unwrap();
    let handle = app.handle();
    let (queue, mut events) = JobQueue::new(handle.clone());
    let gate = handle.lock_writes().await;

    let operation = if put {
        app.plan_put(
            local_root.join("local.txt").to_string_lossy().into_owned(),
            Some("peer".into()),
            None,
            false,
        )
        .unwrap()
    } else {
        app.plan_get("remote.txt".into(), Some("peer".into()), None, false)
            .unwrap()
    };
    let id = queue.submit(operation).unwrap();
    app.forget_vault("peer".into()).unwrap();
    app.register_vault(new_cfg).unwrap();
    drop(gate);

    let snapshot = wait_finished(&mut events, id).await;
    assert_stale_failure(&snapshot);
    assert_eq!(
        std::fs::read(local_root.join("local.txt")).unwrap(),
        b"local"
    );
    assert_eq!(std::fs::read(old_peer.join("remote.txt")).unwrap(), b"old");
    assert_eq!(std::fs::read(new_peer.join("remote.txt")).unwrap(), b"new");
    assert!(!old_peer.join("local.txt").exists());
    assert!(!new_peer.join("local.txt").exists());
    assert!(!local_root.join("remote.txt").exists());
}

#[tokio::test]
async fn queued_put_and_get_refuse_a_replaced_peer_vault() {
    queued_io_refuses_replaced_peer(true).await;
    queued_io_refuses_replaced_peer(false).await;
}

async fn queued_io_refuses_replaced_local(put: bool) {
    let dir = tempfile::tempdir().unwrap();
    let local_root = dir.path().join("local");
    let replacement_root = dir.path().join("replacement-local");
    let peer_root = dir.path().join("peer");
    std::fs::create_dir_all(&local_root).unwrap();
    std::fs::create_dir_all(&replacement_root).unwrap();
    std::fs::create_dir_all(&peer_root).unwrap();
    std::fs::write(local_root.join("local.txt"), b"local").unwrap();
    std::fs::write(replacement_root.join("replacement.txt"), b"replacement").unwrap();
    std::fs::write(peer_root.join("remote.txt"), b"remote").unwrap();
    let peer_cfg = write_config(dir.path(), "peer.toml", "peer", &peer_root);
    let local_cfg = write_config(dir.path(), "local.toml", "LOCAL", &replacement_root);
    let mut app = App::open_user_session(
        dir.path().join("state/session.toml"),
        local_root.clone(),
        &[peer_cfg],
    )
    .unwrap();
    let handle = app.handle();
    let (queue, mut events) = JobQueue::new(handle.clone());
    let gate = handle.lock_writes().await;

    let operation = if put {
        app.plan_put(
            local_root.join("local.txt").to_string_lossy().into_owned(),
            Some("peer".into()),
            None,
            false,
        )
        .unwrap()
    } else {
        app.plan_get("remote.txt".into(), Some("peer".into()), None, false)
            .unwrap()
    };
    let id = queue.submit(operation).unwrap();
    app.new_vault(local_cfg).unwrap();
    drop(gate);

    let snapshot = wait_finished(&mut events, id).await;
    assert_stale_failure(&snapshot);
    assert_eq!(
        std::fs::read(local_root.join("local.txt")).unwrap(),
        b"local"
    );
    assert_eq!(
        std::fs::read(replacement_root.join("replacement.txt")).unwrap(),
        b"replacement"
    );
    assert_eq!(
        std::fs::read(peer_root.join("remote.txt")).unwrap(),
        b"remote"
    );
    assert!(!peer_root.join("local.txt").exists());
    assert!(!local_root.join("remote.txt").exists());
    assert!(!replacement_root.join("remote.txt").exists());
    assert!(!replacement_root.join("local.txt").exists());
}

#[tokio::test]
async fn queued_put_and_get_refuse_a_replaced_local_vault() {
    queued_io_refuses_replaced_local(true).await;
    queued_io_refuses_replaced_local(false).await;
}

#[tokio::test]
async fn get_with_default_destination_works_for_a_rootless_local_origin() {
    let local_root = tempfile::tempdir().unwrap();
    let remote_root = tempfile::tempdir().unwrap();
    std::fs::write(remote_root.path().join("remote.txt"), b"remote-data").unwrap();
    let local = Vault::from_parts(
        "LOCAL".to_string(),
        Arc::new(NoRenameOrigin {
            inner: OriginFileSystem::new(local_root.path().to_path_buf()),
        }),
        ObjectId::from(""),
    )
    .unwrap();
    let mut app = app_with(vec![
        local,
        fs_vault("peer", remote_root.path().to_path_buf()),
    ]);

    app.get("remote.txt".into(), Some("peer".into()), None)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(local_root.path().join("remote.txt")).unwrap(),
        b"remote-data"
    );

    let error = app.local_vault_directory(local_root.path()).unwrap_err();
    assert!(
        error.to_string().contains("has no local folder root"),
        "{error}"
    );
    let explicit = local_root.path().to_string_lossy().into_owned();
    let error = app
        .plan_get(
            "remote.txt".into(),
            Some("peer".into()),
            Some(explicit),
            false,
        )
        .unwrap_err();
    assert!(
        error.to_string().contains("has no local folder root"),
        "{error}"
    );
}

#[tokio::test]
async fn a_batch_of_queued_operations_stops_before_touching_a_replaced_vault() {
    let dir = tempfile::tempdir().unwrap();
    let old_root = dir.path().join("old");
    let new_root = dir.path().join("new");
    std::fs::create_dir_all(&old_root).unwrap();
    std::fs::create_dir_all(&new_root).unwrap();
    std::fs::write(old_root.join("notes"), b"original").unwrap();
    std::fs::write(new_root.join("notes"), b"replacement").unwrap();
    let old_cfg = write_config(dir.path(), "old.toml", "A", &old_root);
    let new_cfg = write_config(dir.path(), "new.toml", "A", &new_root);
    let mut app = App::with_session_file(dir.path().join("session.toml"));
    app.register_vault(old_cfg).unwrap();
    let handle = app.handle();
    let (queue, mut events) = JobQueue::new(handle.clone());
    let gate = handle.lock_writes().await;

    let batch = vec![
        app.plan_delete("A:/notes".into(), None, false).unwrap(),
        app.plan_mkdir("A:/newdir".into(), None).unwrap(),
        app.plan_touch("A:/new.txt".into(), None).unwrap(),
    ];
    let id = queue.submit_batch(batch).unwrap();
    app.forget_vault("A".into()).unwrap();
    app.register_vault(new_cfg).unwrap();
    drop(gate);

    let snapshot = wait_finished(&mut events, id).await;
    assert_stale_failure(&snapshot);
    assert_eq!(
        std::fs::read(new_root.join("notes")).unwrap(),
        b"replacement"
    );
    assert!(!new_root.join("newdir").exists());
    assert!(!new_root.join("new.txt").exists());
    assert_eq!(std::fs::read(old_root.join("notes")).unwrap(), b"original");
}

#[tokio::test]
async fn a_delete_planned_from_the_current_vault_is_refused_after_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let old_root = dir.path().join("old");
    let new_root = dir.path().join("new");
    std::fs::create_dir_all(old_root.join("docs")).unwrap();
    std::fs::create_dir_all(new_root.join("docs")).unwrap();
    std::fs::write(old_root.join("docs/notes"), b"original").unwrap();
    std::fs::write(new_root.join("docs/notes"), b"replacement").unwrap();
    let old_cfg = write_config(dir.path(), "old.toml", "A", &old_root);
    let new_cfg = write_config(dir.path(), "new.toml", "A", &new_root);
    let mut app = App::with_session_file(dir.path().join("session.toml"));
    app.register_vault(old_cfg).unwrap();
    app.select("A".into()).unwrap();
    app.cd(Some("docs".into())).await.unwrap();
    let handle = app.handle();
    let (queue, mut events) = JobQueue::new(handle.clone());
    let gate = handle.lock_writes().await;

    let operation = app.plan_delete("notes".into(), None, false).unwrap();
    let id = queue.submit(operation).unwrap();
    app.forget_vault("A".into()).unwrap();
    app.register_vault(new_cfg).unwrap();
    drop(gate);

    let snapshot = wait_finished(&mut events, id).await;
    assert_stale_failure(&snapshot);
    assert_eq!(
        std::fs::read(new_root.join("docs/notes")).unwrap(),
        b"replacement"
    );
    assert_eq!(
        std::fs::read(old_root.join("docs/notes")).unwrap(),
        b"original"
    );
}

#[tokio::test]
async fn an_unchanged_registration_still_runs_a_queued_delete() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("A");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("notes"), b"old").unwrap();
    let cfg = write_config(dir.path(), "a.toml", "A", &root);
    let mut app = App::with_session_file(dir.path().join("session.toml"));
    app.register_vault(cfg).unwrap();
    let handle = app.handle();
    let (queue, mut events) = JobQueue::new(handle.clone());
    let gate = handle.lock_writes().await;

    let operation = app.plan_delete("A:/notes".into(), None, false).unwrap();
    let id = queue.submit(operation).unwrap();
    drop(gate);

    let snapshot = wait_finished(&mut events, id).await;
    assert_eq!(snapshot.state, JobState::Succeeded, "{snapshot:?}");
    assert!(!root.join("notes").exists());
}

#[tokio::test]
async fn a_queued_confirmed_file_delete_refuses_a_folder_that_replaced_it() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("item"), b"was a file").unwrap();
    let mut app = app_with(vec![fs_vault("v1", root.path().to_path_buf())]);
    app.select("v1".into()).unwrap();
    let handle = app.handle();
    let (queue, mut events) = JobQueue::new(handle.clone());
    let gate = handle.lock_writes().await;

    let operation = app
        .plan_confirmed_delete("item".into(), None, ConfirmedKind::File)
        .unwrap();
    let id = queue.submit(operation).unwrap();
    std::fs::remove_file(root.path().join("item")).unwrap();
    std::fs::create_dir(root.path().join("item")).unwrap();
    std::fs::write(root.path().join("item/keep.txt"), b"keep").unwrap();
    drop(gate);

    let snapshot = wait_finished(&mut events, id).await;
    assert_eq!(snapshot.state, JobState::Failed, "{snapshot:?}");
    let Some(JobOutcome::Failed { error }) = snapshot.outcome else {
        panic!("expected a kind-change failure, got {:?}", snapshot.outcome);
    };
    assert!(
        error.contains("was a file when you confirmed deleting it and is now a folder"),
        "{error}"
    );
    assert!(root.path().join("item").is_dir());
    assert_eq!(
        std::fs::read(root.path().join("item/keep.txt")).unwrap(),
        b"keep"
    );
}

#[tokio::test]
async fn a_queued_confirmed_delete_batch_runs_untouched_targets_and_keeps_the_swapped_one() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("folder")).unwrap();
    std::fs::write(root.path().join("folder/inside.txt"), b"inside").unwrap();
    std::fs::write(root.path().join("plain.txt"), b"plain").unwrap();
    std::fs::write(root.path().join("swapped.txt"), b"was a file").unwrap();
    let mut app = app_with(vec![fs_vault("v1", root.path().to_path_buf())]);
    app.select("v1".into()).unwrap();
    let handle = app.handle();
    let (queue, mut events) = JobQueue::new(handle.clone());
    let gate = handle.lock_writes().await;

    // A batch stops at its first failure, so the swapped file is last: the untouched folder
    // and file are deleted before its kind check refuses it.
    let operations = vec![
        app.plan_confirmed_delete("folder".into(), None, ConfirmedKind::Folder)
            .unwrap(),
        app.plan_confirmed_delete("plain.txt".into(), None, ConfirmedKind::File)
            .unwrap(),
        app.plan_confirmed_delete("swapped.txt".into(), None, ConfirmedKind::File)
            .unwrap(),
    ];
    let id = queue.submit_batch(operations).unwrap();
    std::fs::remove_file(root.path().join("swapped.txt")).unwrap();
    std::fs::create_dir(root.path().join("swapped.txt")).unwrap();
    std::fs::write(root.path().join("swapped.txt/keep.txt"), b"keep").unwrap();
    drop(gate);

    let snapshot = wait_finished(&mut events, id).await;
    assert_eq!(snapshot.state, JobState::Failed, "{snapshot:?}");
    let Some(JobOutcome::Failed { error }) = snapshot.outcome else {
        panic!("expected a kind-change failure, got {:?}", snapshot.outcome);
    };
    assert!(
        error.contains("was a file when you confirmed deleting it and is now a folder"),
        "{error}"
    );
    assert!(!root.path().join("folder").exists());
    assert!(!root.path().join("plain.txt").exists());
    assert!(root.path().join("swapped.txt").is_dir());
    assert_eq!(
        std::fs::read(root.path().join("swapped.txt/keep.txt")).unwrap(),
        b"keep"
    );
}

#[tokio::test]
async fn queued_delete_and_move_refuse_a_same_path_reload() {
    for delete in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let old_root = dir.path().join("old");
        let new_root = dir.path().join("new");
        let b_root = dir.path().join("b");
        std::fs::create_dir_all(&old_root).unwrap();
        std::fs::create_dir_all(&new_root).unwrap();
        std::fs::create_dir_all(&b_root).unwrap();
        std::fs::write(old_root.join("notes"), b"original").unwrap();
        std::fs::write(new_root.join("notes"), b"replacement").unwrap();
        let old_cfg = write_config(dir.path(), "a.toml", "A", &old_root);
        let b_cfg = write_config(dir.path(), "b.toml", "B", &b_root);
        let mut app = App::with_session_file(dir.path().join("session.toml"));
        app.register_vault(old_cfg.clone()).unwrap();
        app.register_vault(b_cfg).unwrap();
        app.select("A".into()).unwrap();
        let handle = app.handle();
        let (queue, mut events) = JobQueue::new(handle.clone());
        let gate = handle.lock_writes().await;

        let operation = if delete {
            app.plan_delete("A:/notes".into(), None, false).unwrap()
        } else {
            app.plan_mv("A:/notes".into(), "B:/notes".into(), None, false)
                .unwrap()
        };
        let id = queue.submit(operation).unwrap();
        VaultConfig::new(
            "A".into(),
            ObjectId::default(),
            OriginConfig::Fs {
                root: new_root.clone(),
            },
        )
        .save(&old_cfg)
        .unwrap();
        assert!(app.register_vault_outcome(old_cfg).unwrap().replaced);
        drop(gate);

        let snapshot = wait_finished(&mut events, id).await;
        assert_stale_failure(&snapshot);
        assert_eq!(std::fs::read(old_root.join("notes")).unwrap(), b"original");
        assert_eq!(
            std::fs::read(new_root.join("notes")).unwrap(),
            b"replacement"
        );
        assert!(
            !b_root.join("notes").exists(),
            "a stale operation must not write to B (delete={delete})"
        );
    }
}

#[tokio::test]
async fn planning_after_reregistration_binds_the_new_vault() {
    let dir = tempfile::tempdir().unwrap();
    let old_root = dir.path().join("old");
    let new_root = dir.path().join("new");
    std::fs::create_dir_all(&old_root).unwrap();
    std::fs::create_dir_all(&new_root).unwrap();
    std::fs::write(old_root.join("notes"), b"original").unwrap();
    std::fs::write(new_root.join("notes"), b"replacement").unwrap();
    let old_cfg = write_config(dir.path(), "old.toml", "A", &old_root);
    let new_cfg = write_config(dir.path(), "new.toml", "A", &new_root);
    let mut app = App::with_session_file(dir.path().join("session.toml"));
    app.register_vault(old_cfg).unwrap();
    app.forget_vault("A".into()).unwrap();
    app.register_vault(new_cfg).unwrap();
    let handle = app.handle();
    let (queue, mut events) = JobQueue::new(handle.clone());

    let operation = app.plan_delete("A:/notes".into(), None, false).unwrap();
    let id = queue.submit(operation).unwrap();
    let snapshot = wait_finished(&mut events, id).await;
    assert_eq!(snapshot.state, JobState::Succeeded, "{snapshot:?}");
    assert!(!new_root.join("notes").exists());
    assert_eq!(std::fs::read(old_root.join("notes")).unwrap(), b"original");
}

#[tokio::test]
async fn planning_from_a_bound_source_refuses_a_replaced_vault_before_anything_changes() {
    let dir = tempfile::tempdir().unwrap();
    let old_root = dir.path().join("old");
    let new_root = dir.path().join("new");
    let b_root = dir.path().join("b");
    std::fs::create_dir_all(&old_root).unwrap();
    std::fs::create_dir_all(&new_root).unwrap();
    std::fs::create_dir_all(&b_root).unwrap();
    std::fs::write(old_root.join("notes"), b"original").unwrap();
    std::fs::write(new_root.join("notes"), b"replacement").unwrap();
    let old_cfg = write_config(dir.path(), "old.toml", "A", &old_root);
    let new_cfg = write_config(dir.path(), "new.toml", "A", &new_root);
    let b_cfg = write_config(dir.path(), "b.toml", "B", &b_root);
    let mut app = App::with_session_file(dir.path().join("session.toml"));
    app.register_vault(old_cfg).unwrap();
    app.register_vault(b_cfg).unwrap();
    let source_vault = app.bind("A").unwrap();
    let source = PathBuf::from("/notes");

    app.forget_vault("A".into()).unwrap();
    app.register_vault(new_cfg).unwrap();

    for delete_source in [false, true] {
        let error = if delete_source {
            app.plan_mv_from(
                source_vault.clone(),
                source.clone(),
                "B:/notes".into(),
                false,
            )
            .unwrap_err()
        } else {
            app.plan_cp_from(
                source_vault.clone(),
                source.clone(),
                "B:/notes".into(),
                false,
            )
            .unwrap_err()
        };
        assert!(is_stale_registration(&error), "{error}");
        assert!(
            error
                .to_string()
                .contains("was forgotten or replaced after this was planned"),
            "{error}"
        );
        assert!(error.to_string().contains("nothing was changed"), "{error}");
    }
    assert_eq!(std::fs::read(old_root.join("notes")).unwrap(), b"original");
    assert_eq!(
        std::fs::read(new_root.join("notes")).unwrap(),
        b"replacement"
    );
    assert!(!b_root.join("notes").exists());
}

#[tokio::test]
async fn a_queued_move_from_a_bound_source_refuses_a_replaced_vault() {
    let dir = tempfile::tempdir().unwrap();
    let old_root = dir.path().join("old");
    let new_root = dir.path().join("new");
    let b_root = dir.path().join("b");
    std::fs::create_dir_all(&old_root).unwrap();
    std::fs::create_dir_all(&new_root).unwrap();
    std::fs::create_dir_all(&b_root).unwrap();
    std::fs::write(old_root.join("notes"), b"original").unwrap();
    std::fs::write(new_root.join("notes"), b"replacement").unwrap();
    let old_cfg = write_config(dir.path(), "old.toml", "A", &old_root);
    let new_cfg = write_config(dir.path(), "new.toml", "A", &new_root);
    let b_cfg = write_config(dir.path(), "b.toml", "B", &b_root);
    let mut app = App::with_session_file(dir.path().join("session.toml"));
    app.register_vault(old_cfg).unwrap();
    app.register_vault(b_cfg).unwrap();
    let handle = app.handle();
    let (queue, mut events) = JobQueue::new(handle.clone());
    let gate = handle.lock_writes().await;

    let operation = app
        .plan_mv_from(
            app.bind("A").unwrap(),
            PathBuf::from("/notes"),
            "B:/notes".into(),
            false,
        )
        .unwrap();
    let id = queue.submit(operation).unwrap();
    app.forget_vault("A".into()).unwrap();
    app.register_vault(new_cfg).unwrap();
    drop(gate);

    let snapshot = wait_finished(&mut events, id).await;
    assert_stale_failure(&snapshot);
    assert_eq!(std::fs::read(old_root.join("notes")).unwrap(), b"original");
    assert_eq!(
        std::fs::read(new_root.join("notes")).unwrap(),
        b"replacement"
    );
    assert!(!b_root.join("notes").exists());
}

#[tokio::test]
async fn a_copy_planned_from_an_unchanged_bound_source_copies() {
    let dir = tempfile::tempdir().unwrap();
    let a_root = dir.path().join("a");
    let b_root = dir.path().join("b");
    std::fs::create_dir_all(&a_root).unwrap();
    std::fs::create_dir_all(&b_root).unwrap();
    std::fs::write(a_root.join("notes"), b"original").unwrap();
    let a_cfg = write_config(dir.path(), "a.toml", "A", &a_root);
    let b_cfg = write_config(dir.path(), "b.toml", "B", &b_root);
    let mut app = App::with_session_file(dir.path().join("session.toml"));
    app.register_vault(a_cfg).unwrap();
    app.register_vault(b_cfg).unwrap();
    let source_vault = app.bind("A").unwrap();
    let handle = app.handle();
    let (queue, mut events) = JobQueue::new(handle.clone());

    let operation = app
        .plan_cp_from(
            source_vault,
            PathBuf::from("/notes"),
            "B:/notes".into(),
            false,
        )
        .unwrap();
    let id = queue.submit(operation).unwrap();
    let snapshot = wait_finished(&mut events, id).await;
    assert_eq!(snapshot.state, JobState::Succeeded, "{snapshot:?}");
    assert_eq!(std::fs::read(b_root.join("notes")).unwrap(), b"original");
    assert_eq!(std::fs::read(a_root.join("notes")).unwrap(), b"original");
}

// --- cancellable transfers outside the queue (upload/download/rename) ---

fn cancel_on_first_bytes() -> (CancelToken, Progress) {
    let token = CancelToken::new();
    let progress = Progress::new({
        let token = token.clone();
        move |event| {
            if matches!(event, TransferEvent::Bytes(_)) {
                token.cancel();
            }
        }
    })
    .with_cancel(token.clone());
    (token, progress)
}

#[tokio::test]
async fn upload_and_download_stop_mid_stream_and_clean_up() {
    let remote_root = tempfile::tempdir().unwrap();
    let app = app_with(vec![fs_vault("v1", remote_root.path().to_path_buf())]);
    let handle = app.handle();
    let vault = handle.bind("v1").unwrap();

    let local_dir = tempfile::tempdir().unwrap();
    let local_file = local_dir.path().join("big.bin");
    std::fs::write(&local_file, vec![b'x'; 256 * 1024]).unwrap();
    let (token, progress) = cancel_on_first_bytes();
    let error = handle
        .upload(
            &local_file,
            &vault,
            Path::new("/"),
            None,
            false,
            Some(&progress),
        )
        .await
        .unwrap_err();
    assert!(error.downcast_ref::<Cancelled>().is_some(), "{error}");
    assert!(token.is_cancelled());
    assert!(
        !remote_root.path().join("big.bin").exists(),
        "partial upload left behind"
    );

    std::fs::write(
        remote_root.path().join("remote.bin"),
        vec![b'y'; 256 * 1024],
    )
    .unwrap();
    let target = tempfile::tempdir().unwrap();
    let (token, progress) = cancel_on_first_bytes();
    let error = handle
        .download(
            &vault,
            Path::new("/remote.bin"),
            target.path(),
            None,
            false,
            Some(&progress),
        )
        .await
        .unwrap_err();
    assert!(error.downcast_ref::<Cancelled>().is_some(), "{error}");
    assert!(token.is_cancelled());
    assert!(
        !target.path().join("remote.bin").exists(),
        "partial download left behind"
    );
}

#[tokio::test]
async fn rename_fallback_cancellation_cleans_up_and_keeps_the_source() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("big.bin"), vec![b'z'; 256 * 1024]).unwrap();
    let origin = NoRenameOrigin {
        inner: OriginFileSystem::new(root.path().to_path_buf()),
    };
    let vault = Vault::from_parts("v1".to_string(), Arc::new(origin), ObjectId::from("")).unwrap();
    let app = app_with(vec![vault]);
    let (_token, progress) = cancel_on_first_bytes();
    let handle = app.handle();
    let v1 = handle.bind("v1").unwrap();

    let error = handle
        .rename_with_progress(&v1, Path::new("/big.bin"), "renamed.bin", Some(&progress))
        .await
        .unwrap_err();
    assert!(error.downcast_ref::<Cancelled>().is_some(), "{error}");
    assert!(
        !root.path().join("renamed.bin").exists(),
        "partial rename left behind"
    );
    assert!(root.path().join("big.bin").is_file(), "source must stay");
    assert_eq!(
        std::fs::metadata(root.path().join("big.bin"))
            .unwrap()
            .len(),
        256 * 1024
    );
}
