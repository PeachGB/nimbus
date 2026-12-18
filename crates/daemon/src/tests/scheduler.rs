use super::*;
use crate::{
    auth::{Auth, AuthConfig},
    config::JobConfig,
};
use chrono::TimeZone;
use nimbus_vault::{
    error::VaultError,
    object::{Object, ObjectId},
    origin::{ByteStream, fs::OriginFileSystem},
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime},
};
use tokio::sync::Notify;

fn local(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> DateTime<Local> {
    Local
        .with_ymd_and_hms(year, month, day, hour, minute, 0)
        .single()
        .expect("unambiguous local time")
}

fn fixed_clock(time: DateTime<Local>) -> Clock {
    Arc::new(move || time)
}

/// A wall clock the test can move while a scheduler task is waiting, so forward and
/// backward jumps can be simulated without waiting for real time to pass.
struct MovableClock {
    now: Arc<Mutex<DateTime<Local>>>,
}

impl MovableClock {
    fn new(time: DateTime<Local>) -> Self {
        MovableClock {
            now: Arc::new(Mutex::new(time)),
        }
    }

    fn clock(&self) -> Clock {
        let now = self.now.clone();
        Arc::new(move || *now.lock().unwrap())
    }

    fn set(&self, time: DateTime<Local>) {
        *self.now.lock().unwrap() = time;
    }
}

fn fs_vault(name: &str, root: &Path) -> Vault {
    Vault::from_parts(
        name.to_string(),
        Arc::new(OriginFileSystem::new(root.to_path_buf())),
        ObjectId::from(""),
    )
    .unwrap()
}

fn state_with(vaults: Vec<Vault>) -> AppState {
    let mut map = HashMap::new();
    for vault in vaults {
        map.insert(vault.get_name().clone(), vault);
    }
    AppState::from_parts(map, false, Auth::None)
}

/// A fresh `photos` vault containing one file, plus the temp-dir guard that keeps it alive.
fn vault_with_note() -> (tempfile::TempDir, AppState) {
    let dir = tempfile::tempdir().unwrap();
    let vault_root = dir.path().join("vault");
    std::fs::create_dir_all(&vault_root).unwrap();
    std::fs::write(vault_root.join("notes.txt"), b"hello").unwrap();
    let state = state_with(vec![fs_vault("photos", &vault_root)]);
    (dir, state)
}

fn job(name: &str, vault: &str, remote: impl Into<PathBuf>, direction: Direction) -> JobConfig {
    JobConfig {
        name: name.to_string(),
        vault: vault.to_string(),
        remote: remote.into(),
        direction: direction.to_string(),
        schedule: "0 3 * * *".to_string(),
        force: false,
    }
}

fn config_with(jobs: Vec<JobConfig>) -> Config {
    Config {
        vaults_path: PathBuf::from("/nonexistent/vaults"),
        bind: "127.0.0.1:0".parse().unwrap(),
        read_only: false,
        auth: AuthConfig::None,
        tls: None,
        allow_insecure_http: false,
        access: None,
        jobs,
    }
}

/// Writes an fs origin config pointing at `root`, returning its path.
fn write_fs_remote(dir: &Path, file_name: &str, root: &Path) -> PathBuf {
    let path = dir.join(file_name);
    let config = nimbus_vault::config::OriginConfig::Fs {
        root: root.to_path_buf(),
    };
    std::fs::write(&path, toml::to_string(&config).unwrap()).unwrap();
    path
}

fn fast_options() -> SchedulerOptions {
    SchedulerOptions {
        retry: RetryPolicy {
            max_attempts: 3,
            base_delay: Duration::from_millis(1),
        },
        clock: fixed_clock(local(2026, 1, 1, 2, 0)),
        recheck: Duration::from_millis(10),
        ..SchedulerOptions::default()
    }
}

/// Waits for the named job's status to satisfy `predicate`, failing the test after 5 s.
async fn wait_for(
    state: &AppState,
    name: &str,
    what: &str,
    predicate: impl Fn(&JobStatus) -> bool,
) -> JobStatus {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = state
            .jobs()
            .snapshot()
            .into_iter()
            .find(|status| status.name == name)
            && predicate(&status)
        {
            return status;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!(
                "timed out waiting for job '{name}' to become {what}: {:?}",
                state.jobs().snapshot()
            );
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn set_modified(path: &Path, seconds_since_epoch: u64) {
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds_since_epoch))
        .unwrap();
}

// --- A test origin that blocks or fails on demand ---

/// `push` calls `get` on the destination before creating a missing file, and again after `put`
/// to fingerprint the placeholder it created. This origin makes the first `get` block on a gate
/// (for no-overlap/shutdown tests) or fail for the first N calls (for retry tests), and
/// otherwise behaves like an empty destination. `gets` counts every call, including the
/// post-`put` lookup.
struct ScriptedOrigin {
    entered: Arc<Notify>,
    gate: Arc<Notify>,
    gated: bool,
    panics: Arc<AtomicBool>,
    fail_remaining: Arc<AtomicUsize>,
    gets: Arc<AtomicUsize>,
    puts: Arc<AtomicUsize>,
}

impl ScriptedOrigin {
    fn new() -> Self {
        self::ScriptedOrigin::with_gate(false)
    }

    /// An origin whose first `get` blocks on the gate until the test opens it.
    fn gated() -> Self {
        self::ScriptedOrigin::with_gate(true)
    }

    fn with_gate(gated: bool) -> Self {
        ScriptedOrigin {
            entered: Arc::new(Notify::new()),
            gate: Arc::new(Notify::new()),
            gated,
            panics: Arc::new(AtomicBool::new(false)),
            fail_remaining: Arc::new(AtomicUsize::new(0)),
            gets: Arc::new(AtomicUsize::new(0)),
            puts: Arc::new(AtomicUsize::new(0)),
        }
    }
}

#[async_trait::async_trait]
impl Origin for ScriptedOrigin {
    async fn fetch(&self, id: &ObjectId) -> nimbus_vault::VaultResult<ByteStream> {
        Err(VaultError::NotFound(id.to_string()))
    }

    async fn list(&self, _id: &ObjectId) -> nimbus_vault::VaultResult<Vec<Object>> {
        Ok(Vec::new())
    }

    async fn get(&self, id: &ObjectId) -> nimbus_vault::VaultResult<Object> {
        let call = self.gets.fetch_add(1, Ordering::SeqCst);
        self.entered.notify_one();
        if self.panics.load(Ordering::SeqCst) {
            panic!("simulated origin panic");
        }
        if self.gated && call == 0 {
            self.gate.notified().await;
        }
        let remaining = self.fail_remaining.load(Ordering::SeqCst);
        if remaining > 0 {
            self.fail_remaining.store(remaining - 1, Ordering::SeqCst);
            Err(VaultError::OriginError(
                "simulated origin failure".to_string(),
            ))
        } else {
            Err(VaultError::NotFound(id.to_string()))
        }
    }

    async fn put(
        &self,
        object: &mut Object,
        _destination: &ObjectId,
    ) -> nimbus_vault::VaultResult<Object> {
        self.puts.fetch_add(1, Ordering::SeqCst);
        Ok(object.clone())
    }

    async fn send(&self, _object: &Object, _payload: ByteStream) -> nimbus_vault::VaultResult<()> {
        Ok(())
    }

    async fn delete(&self, _id: &ObjectId) -> nimbus_vault::VaultResult<()> {
        Ok(())
    }
}

/// Scheduler options whose only job gets a clone of `origin`'s handles instead of opening its
/// remote file.
fn scripted_options(origin: &ScriptedOrigin, clock: Clock) -> SchedulerOptions {
    let handles = ScriptedHandles {
        entered: origin.entered.clone(),
        gate: origin.gate.clone(),
        gated: origin.gated,
        panics: origin.panics.clone(),
        fail_remaining: origin.fail_remaining.clone(),
        gets: origin.gets.clone(),
        puts: origin.puts.clone(),
    };
    SchedulerOptions {
        replace_remote: Some(Arc::new(move |_| {
            Ok(Box::new(ScriptedOrigin {
                entered: handles.entered.clone(),
                gate: handles.gate.clone(),
                gated: handles.gated,
                panics: handles.panics.clone(),
                fail_remaining: handles.fail_remaining.clone(),
                gets: handles.gets.clone(),
                puts: handles.puts.clone(),
            }) as Box<dyn Origin>)
        })),
        retry: RetryPolicy {
            max_attempts: 3,
            base_delay: Duration::from_millis(1),
        },
        clock,
        recheck: Duration::from_millis(10),
    }
}

/// Starts a scheduler whose only job gets `origin` instead of opening its remote file.
fn start_scripted(state: &AppState, origin: ScriptedOrigin) -> Result<(Scheduler, ScriptedOrigin)> {
    let config = config_with(vec![job(
        "nightly",
        "photos",
        "/unused/remote.toml",
        Direction::Push,
    )]);
    let options = scripted_options(&origin, fixed_clock(local(2026, 1, 1, 2, 0)));
    let scheduler = Scheduler::start_with(&config, state, options)?;
    Ok((scheduler, origin))
}

/// A one-job `nightly` push scheduler over [`vault_with_note`] with a [`MovableClock`] and
/// the test's chosen recheck interval, for clock-jump and long-wait shutdown tests.
struct MovableScriptedEnv {
    _dir: tempfile::TempDir,
    state: AppState,
    clock: MovableClock,
    scheduler: Scheduler,
    origin: ScriptedOrigin,
}

impl MovableScriptedEnv {
    fn start(
        schedule: &str,
        start: DateTime<Local>,
        origin: ScriptedOrigin,
        recheck: Duration,
    ) -> Self {
        let (dir, state) = vault_with_note();
        let clock = MovableClock::new(start);
        let mut configured = job("nightly", "photos", "/unused/remote.toml", Direction::Push);
        configured.schedule = schedule.to_string();
        let options = SchedulerOptions {
            recheck,
            ..scripted_options(&origin, clock.clock())
        };
        let scheduler =
            Scheduler::start_with(&config_with(vec![configured]), &state, options).unwrap();
        MovableScriptedEnv {
            _dir: dir,
            state,
            clock,
            scheduler,
            origin,
        }
    }
}

struct ScriptedHandles {
    entered: Arc<Notify>,
    gate: Arc<Notify>,
    gated: bool,
    panics: Arc<AtomicBool>,
    fail_remaining: Arc<AtomicUsize>,
    gets: Arc<AtomicUsize>,
    puts: Arc<AtomicUsize>,
}

/// An fs origin whose first `fetch` returns a stream that errors before yielding any bytes;
/// later fetches read normally. Reproduces a sync attempt failing after `put` created a
/// destination placeholder.
struct FailOnceFetchOrigin {
    inner: OriginFileSystem,
    fail_next_fetch: AtomicBool,
    fetches: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl Origin for FailOnceFetchOrigin {
    async fn fetch(&self, id: &ObjectId) -> nimbus_vault::VaultResult<ByteStream> {
        self.fetches.fetch_add(1, Ordering::SeqCst);
        if self.fail_next_fetch.swap(false, Ordering::SeqCst) {
            return Ok(Box::pin(futures::stream::once(async {
                Err::<bytes::Bytes, _>(VaultError::OriginError(
                    "simulated source stream failure".to_string(),
                ))
            })));
        }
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

    async fn send(&self, object: &Object, payload: ByteStream) -> nimbus_vault::VaultResult<()> {
        self.inner.send(object, payload).await
    }

    async fn delete(&self, id: &ObjectId) -> nimbus_vault::VaultResult<()> {
        self.inner.delete(id).await
    }
}

// --- Real pushes, pulls and conflicts against fs origins ---

#[tokio::test]
async fn a_job_pushes_new_files_and_a_rerun_transfers_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let vault_root = dir.path().join("vault");
    let remote_root = dir.path().join("remote");
    std::fs::create_dir_all(&vault_root).unwrap();
    std::fs::create_dir_all(&remote_root).unwrap();
    std::fs::write(vault_root.join("notes.txt"), b"hello").unwrap();
    let remote = write_fs_remote(dir.path(), "remote.toml", &remote_root);
    let state = state_with(vec![fs_vault("photos", &vault_root)]);
    let scheduler = Scheduler::start_with(
        &config_with(vec![job("nightly", "photos", &remote, Direction::Push)]),
        &state,
        fast_options(),
    )
    .unwrap();

    assert!(scheduler.trigger("nightly"));
    let first = wait_for(&state, "nightly", "a finished push", |status| {
        status.report.is_some() && !status.running
    })
    .await;
    let report = first.report.as_ref().unwrap();
    assert_eq!(report.copied, 1);
    assert_eq!(report.unchanged, 0);
    assert!(report.conflicts.is_empty());
    assert_eq!(
        std::fs::read(remote_root.join("notes.txt")).unwrap(),
        b"hello"
    );
    assert_eq!(first.next_run, Some(local(2026, 1, 1, 3, 0)));
    assert_eq!(first.state, crate::job::JobState::Scheduled);

    assert!(scheduler.trigger("nightly"));
    let second = wait_for(&state, "nightly", "a no-op rerun", |status| {
        status
            .report
            .as_ref()
            .is_some_and(|report| report.copied == 0 && report.unchanged == 1)
    })
    .await;
    assert_eq!(
        second.report.as_ref().unwrap().conflicts.len(),
        0,
        "{second:?}"
    );
    scheduler.shutdown_and_wait(Duration::from_secs(1)).await;
}

#[tokio::test]
async fn a_job_pulls_files_into_the_served_vault() {
    let dir = tempfile::tempdir().unwrap();
    let vault_root = dir.path().join("vault");
    let remote_root = dir.path().join("remote");
    std::fs::create_dir_all(&vault_root).unwrap();
    std::fs::create_dir_all(&remote_root).unwrap();
    std::fs::write(remote_root.join("notes.txt"), b"from remote").unwrap();
    let remote = write_fs_remote(dir.path(), "remote.toml", &remote_root);
    let state = state_with(vec![fs_vault("photos", &vault_root)]);
    let scheduler = Scheduler::start_with(
        &config_with(vec![job("nightly", "photos", &remote, Direction::Pull)]),
        &state,
        fast_options(),
    )
    .unwrap();

    assert!(scheduler.trigger("nightly"));
    let first = wait_for(&state, "nightly", "a finished pull", |status| {
        status.report.is_some() && !status.running
    })
    .await;
    assert_eq!(first.direction, Direction::Pull);
    assert_eq!(first.report.as_ref().unwrap().copied, 1);
    assert_eq!(
        std::fs::read(vault_root.join("notes.txt")).unwrap(),
        b"from remote"
    );

    assert!(scheduler.trigger("nightly"));
    wait_for(&state, "nightly", "a no-op rerun", |status| {
        status
            .report
            .as_ref()
            .is_some_and(|report| report.copied == 0 && report.unchanged == 1)
    })
    .await;
    scheduler.shutdown_and_wait(Duration::from_secs(1)).await;
}

#[tokio::test]
async fn a_pull_failing_on_its_first_stream_is_retried_and_copies_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let vault_root = dir.path().join("vault");
    let remote_root = dir.path().join("remote");
    std::fs::create_dir_all(&vault_root).unwrap();
    std::fs::create_dir_all(&remote_root).unwrap();
    let remote_file = remote_root.join("notes.txt");
    std::fs::write(&remote_file, b"from remote").unwrap();
    // Older than the empty placeholder a failed first attempt would create, so a leftover
    // placeholder would look newer and turn the retry into a conflict instead of a copy.
    set_modified(&remote_file, 1_700_000_000);
    let fetches = Arc::new(AtomicUsize::new(0));
    let fetches_for_remote = fetches.clone();
    let remote_root_for_closure = remote_root.clone();
    let options = SchedulerOptions {
        replace_remote: Some(Arc::new(move |_| {
            Ok(Box::new(FailOnceFetchOrigin {
                inner: OriginFileSystem::new(remote_root_for_closure.clone()),
                fail_next_fetch: AtomicBool::new(true),
                fetches: fetches_for_remote.clone(),
            }) as Box<dyn Origin>)
        })),
        retry: RetryPolicy {
            max_attempts: 3,
            base_delay: Duration::from_millis(1),
        },
        clock: fixed_clock(local(2026, 1, 1, 2, 0)),
        recheck: Duration::from_millis(10),
    };
    let state = state_with(vec![fs_vault("photos", &vault_root)]);
    let scheduler = Scheduler::start_with(
        &config_with(vec![job(
            "nightly",
            "photos",
            "/unused/remote.toml",
            Direction::Pull,
        )]),
        &state,
        options,
    )
    .unwrap();

    assert!(scheduler.trigger("nightly"));
    let status = wait_for(&state, "nightly", "a successful retried pull", |status| {
        status.report.is_some() && !status.running
    })
    .await;

    let report = status.report.as_ref().unwrap();
    assert_eq!(report.copied, 1);
    assert_eq!(status.error, None);
    assert!(report.conflicts.is_empty(), "{status:?}");
    assert_eq!(
        std::fs::read(vault_root.join("notes.txt")).unwrap(),
        b"from remote"
    );
    assert_eq!(fetches.load(Ordering::SeqCst), 2);
    scheduler.shutdown_and_wait(Duration::from_secs(1)).await;
}

#[tokio::test]
async fn read_only_only_limits_the_http_api_not_scheduled_jobs() {
    let dir = tempfile::tempdir().unwrap();
    let vault_root = dir.path().join("vault");
    let remote_root = dir.path().join("remote");
    std::fs::create_dir_all(&vault_root).unwrap();
    std::fs::create_dir_all(&remote_root).unwrap();
    std::fs::write(remote_root.join("notes.txt"), b"from remote").unwrap();
    let remote = write_fs_remote(dir.path(), "remote.toml", &remote_root);
    // read_only refuses HTTP writes; a config-defined pull still writes into the served vault.
    let state = AppState::from_parts(
        HashMap::from([("photos".to_string(), fs_vault("photos", &vault_root))]),
        true,
        Auth::None,
    );
    let scheduler = Scheduler::start_with(
        &config_with(vec![job("nightly", "photos", &remote, Direction::Pull)]),
        &state,
        fast_options(),
    )
    .unwrap();

    assert!(scheduler.trigger("nightly"));
    let status = wait_for(
        &state,
        "nightly",
        "a pull on a read-only server",
        |status| status.report.is_some() && !status.running,
    )
    .await;
    assert_eq!(status.report.as_ref().unwrap().copied, 1);
    assert_eq!(
        std::fs::read(vault_root.join("notes.txt")).unwrap(),
        b"from remote"
    );
    scheduler.shutdown_and_wait(Duration::from_secs(1)).await;
}

#[tokio::test]
async fn a_conflict_is_reported_and_left_untouched_unless_force_is_set() {
    let dir = tempfile::tempdir().unwrap();
    let vault_root = dir.path().join("vault");
    let remote_root = dir.path().join("remote");
    std::fs::create_dir_all(&vault_root).unwrap();
    std::fs::create_dir_all(&remote_root).unwrap();
    let local_file = vault_root.join("notes.txt");
    let remote_file = remote_root.join("notes.txt");
    std::fs::write(&local_file, b"local version").unwrap();
    std::fs::write(&remote_file, b"remote newer").unwrap();
    // The remote copy is newer, so a non-forced push must report a conflict instead of
    // overwriting it.
    set_modified(&local_file, 1_700_000_000);
    set_modified(&remote_file, 1_700_000_100);
    let remote = write_fs_remote(dir.path(), "remote.toml", &remote_root);

    let state = state_with(vec![fs_vault("photos", &vault_root)]);
    let scheduler = Scheduler::start_with(
        &config_with(vec![job("nightly", "photos", &remote, Direction::Push)]),
        &state,
        fast_options(),
    )
    .unwrap();
    assert!(scheduler.trigger("nightly"));
    let status = wait_for(&state, "nightly", "a conflict report", |status| {
        status.report.is_some() && !status.running
    })
    .await;
    let report = status.report.as_ref().unwrap();
    assert_eq!(report.copied, 0);
    assert_eq!(report.conflicts.len(), 1, "{report:?}");
    assert_eq!(report.conflicts[0].id, "notes.txt");
    assert!(report.conflicts[0].can_force);
    assert!(
        status.error.is_none(),
        "conflicts are reported, not errors: {status:?}"
    );
    assert_eq!(
        std::fs::read(&remote_file).unwrap(),
        b"remote newer",
        "a conflict must never be overwritten automatically"
    );
    scheduler.shutdown_and_wait(Duration::from_secs(1)).await;

    // With force = true the local copy wins.
    let mut forced_job = job("nightly", "photos", &remote, Direction::Push);
    forced_job.force = true;
    let forced_state = state_with(vec![fs_vault("photos", &vault_root)]);
    let forced = Scheduler::start_with(
        &config_with(vec![forced_job]),
        &forced_state,
        fast_options(),
    )
    .unwrap();
    assert!(forced.trigger("nightly"));
    let status = wait_for(&forced_state, "nightly", "a forced push", |status| {
        status.report.is_some() && !status.running
    })
    .await;
    assert_eq!(status.report.as_ref().unwrap().copied, 1);
    assert_eq!(std::fs::read(&remote_file).unwrap(), b"local version");
    forced.shutdown_and_wait(Duration::from_secs(1)).await;
}

// --- Retry, backoff and failure state ---

#[test]
fn the_retry_delay_grows_exponentially_from_the_injected_base() {
    let defaults = RetryPolicy::default();
    assert_eq!(defaults.max_attempts, 3);
    assert_eq!(defaults.delay_after_failure(1), Duration::from_secs(1));
    assert_eq!(defaults.delay_after_failure(2), Duration::from_secs(2));

    let fast = RetryPolicy {
        max_attempts: 3,
        base_delay: Duration::from_millis(5),
    };
    assert_eq!(fast.delay_after_failure(1), Duration::from_millis(5));
    assert_eq!(fast.delay_after_failure(2), Duration::from_millis(10));
    assert_eq!(fast.delay_after_failure(3), Duration::from_millis(20));
}

#[tokio::test]
async fn run_with_retry_fails_twice_then_succeeds_without_a_long_sleep() {
    let calls = Arc::new(AtomicUsize::new(0));
    let (_tx, mut stop) = watch::channel(false);
    let started = tokio::time::Instant::now();
    let outcome = run_with_retry(
        "nightly",
        RetryPolicy {
            max_attempts: 3,
            base_delay: Duration::from_millis(1),
        },
        &mut stop,
        || {
            let calls = calls.clone();
            let future: SyncFuture = Box::pin(async move {
                let call = calls.fetch_add(1, Ordering::SeqCst);
                if call < 2 {
                    Err(anyhow!("attempt {call} failed"))
                } else {
                    Ok(SyncReport::default())
                }
            });
            future
        },
    )
    .await;

    assert!(matches!(outcome, RetryOutcome::Succeeded(_)), "{outcome:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "the injected backoff should be milliseconds, not seconds"
    );
}

#[tokio::test]
async fn run_with_retry_gives_up_after_three_failed_attempts() {
    let calls = Arc::new(AtomicUsize::new(0));
    let (_tx, mut stop) = watch::channel(false);
    let outcome = run_with_retry(
        "nightly",
        RetryPolicy {
            max_attempts: 3,
            base_delay: Duration::from_millis(1),
        },
        &mut stop,
        || {
            let calls = calls.clone();
            let future: SyncFuture = Box::pin(async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Err(anyhow!("always failing"))
            });
            future
        },
    )
    .await;

    match outcome {
        RetryOutcome::Failed { error, attempts } => {
            assert_eq!(attempts, 3);
            assert!(error.contains("always failing"), "{error}");
        }
        other => panic!("expected Failed, got {other:?}"),
    }
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn run_with_retry_does_not_start_an_attempt_after_shutdown() {
    let calls = Arc::new(AtomicUsize::new(0));
    let (_tx, mut stop) = watch::channel(true);
    let outcome = run_with_retry("nightly", RetryPolicy::default(), &mut stop, || {
        let calls = calls.clone();
        let future: SyncFuture = Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(SyncReport::default())
        });
        future
    })
    .await;

    assert!(
        matches!(outcome, RetryOutcome::Stopped { attempts: 0, .. }),
        "{outcome:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn shutdown_during_backoff_stops_the_retry_and_does_not_wait_it_out() {
    let calls = Arc::new(AtomicUsize::new(0));
    let (tx, mut stop) = watch::channel(false);
    let stopper = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(10)).await;
        tx.send_replace(true);
    });
    let started = tokio::time::Instant::now();
    let outcome = run_with_retry(
        "nightly",
        RetryPolicy {
            max_attempts: 3,
            base_delay: Duration::from_secs(30),
        },
        &mut stop,
        || {
            let calls = calls.clone();
            let future: SyncFuture = Box::pin(async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Err(anyhow!("failed"))
            });
            future
        },
    )
    .await;
    stopper.await.unwrap();

    assert!(
        matches!(outcome, RetryOutcome::Stopped { attempts: 1, .. }),
        "{outcome:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn a_panicking_sync_marks_the_job_failed_and_the_next_run_can_recover() {
    let dir = tempfile::tempdir().unwrap();
    let vault_root = dir.path().join("vault");
    std::fs::create_dir_all(&vault_root).unwrap();
    std::fs::write(vault_root.join("notes.txt"), b"hello").unwrap();
    let state = state_with(vec![fs_vault("photos", &vault_root)]);
    let origin = ScriptedOrigin::new();
    origin.panics.store(true, Ordering::SeqCst);
    let (scheduler, origin) = start_scripted(&state, origin).unwrap();

    assert!(scheduler.trigger("nightly"));
    let failed = wait_for(&state, "nightly", "the guarded failed state", |status| {
        status.state == crate::job::JobState::Failed && !status.running
    })
    .await;
    assert!(
        failed
            .error
            .as_deref()
            .is_some_and(|error| error.contains("stopped unexpectedly")),
        "{failed:?}"
    );

    // The panic must not leave the job stuck running: the next firing still starts.
    origin.panics.store(false, Ordering::SeqCst);
    assert!(scheduler.trigger("nightly"));
    let recovered = wait_for(&state, "nightly", "a successful next run", |status| {
        status.report.is_some() && !status.running
    })
    .await;
    assert_eq!(recovered.error, None);
    assert_eq!(recovered.state, crate::job::JobState::Scheduled);
    assert_eq!(origin.gets.load(Ordering::SeqCst), 3);
    scheduler.shutdown_and_wait(Duration::from_secs(1)).await;
}

#[tokio::test]
async fn a_failed_run_is_retried_twice_then_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    let vault_root = dir.path().join("vault");
    std::fs::create_dir_all(&vault_root).unwrap();
    std::fs::write(vault_root.join("notes.txt"), b"hello").unwrap();
    let state = state_with(vec![fs_vault("photos", &vault_root)]);
    let origin = ScriptedOrigin::new();
    origin.fail_remaining.store(2, Ordering::SeqCst);
    let (scheduler, origin) = start_scripted(&state, origin).unwrap();

    assert!(scheduler.trigger("nightly"));
    let status = wait_for(
        &state,
        "nightly",
        "a successful run after two failures",
        |status| status.report.is_some() && !status.running,
    )
    .await;

    assert_eq!(status.report.as_ref().unwrap().copied, 1);
    assert_eq!(status.error, None);
    assert_eq!(origin.gets.load(Ordering::SeqCst), 4);
    assert_eq!(origin.puts.load(Ordering::SeqCst), 1);
    scheduler.shutdown_and_wait(Duration::from_secs(1)).await;
}

#[tokio::test]
async fn a_run_failing_three_times_stays_failed_until_the_next_run_then_success_clears_it() {
    let dir = tempfile::tempdir().unwrap();
    let vault_root = dir.path().join("vault");
    std::fs::create_dir_all(&vault_root).unwrap();
    std::fs::write(vault_root.join("notes.txt"), b"hello").unwrap();
    let state = state_with(vec![fs_vault("photos", &vault_root)]);
    let origin = ScriptedOrigin::new();
    origin.fail_remaining.store(3, Ordering::SeqCst);
    let (scheduler, origin) = start_scripted(&state, origin).unwrap();

    assert!(scheduler.trigger("nightly"));
    let failed = wait_for(&state, "nightly", "the failed state", |status| {
        status.state == crate::job::JobState::Failed && !status.running
    })
    .await;
    assert_eq!(origin.gets.load(Ordering::SeqCst), 3);
    assert!(
        failed
            .error
            .as_deref()
            .is_some_and(|error| error.contains("simulated origin failure")),
        "{failed:?}"
    );
    assert!(failed.report.is_none());

    // The job stayed failed until the next run; that run succeeds and clears the error.
    assert!(scheduler.trigger("nightly"));
    let succeeded = wait_for(&state, "nightly", "a successful next run", |status| {
        status.report.is_some() && !status.running
    })
    .await;
    assert_eq!(succeeded.state, crate::job::JobState::Scheduled);
    assert_eq!(succeeded.error, None);
    assert_eq!(succeeded.report.as_ref().unwrap().copied, 1);
    assert_eq!(origin.gets.load(Ordering::SeqCst), 5);
    scheduler.shutdown_and_wait(Duration::from_secs(1)).await;
}

// --- No overlap and shutdown ---

#[tokio::test]
async fn a_firing_while_a_run_is_in_progress_is_skipped_and_logged_as_one_run() {
    let dir = tempfile::tempdir().unwrap();
    let vault_root = dir.path().join("vault");
    std::fs::create_dir_all(&vault_root).unwrap();
    std::fs::write(vault_root.join("notes.txt"), b"hello").unwrap();
    let state = state_with(vec![fs_vault("photos", &vault_root)]);
    let origin = ScriptedOrigin::gated();
    let entered = origin.entered.clone();
    let gate = origin.gate.clone();
    let (scheduler, origin) = start_scripted(&state, origin).unwrap();

    assert!(scheduler.trigger("nightly"));
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .expect("the first run should reach the remote origin");
    assert!(
        wait_for(&state, "nightly", "running", |s| s.running)
            .await
            .running
    );

    // A second firing while the first sync is blocked must not start another sync.
    assert!(scheduler.trigger("nightly"));
    let skipped = wait_for(&state, "nightly", "a recorded skip", |status| {
        status.skipped_runs == 1
    })
    .await;
    assert_eq!(skipped.skipped_runs, 1);
    assert_eq!(origin.gets.load(Ordering::SeqCst), 1);

    // Let the first run finish; no second sync was started for the skipped firing.
    gate.notify_one();
    wait_for(&state, "nightly", "the first run to finish", |status| {
        status.report.is_some() && !status.running
    })
    .await;
    assert_eq!(origin.gets.load(Ordering::SeqCst), 2);
    assert_eq!(origin.puts.load(Ordering::SeqCst), 1);
    scheduler.shutdown_and_wait(Duration::from_secs(1)).await;
}

#[test]
fn a_backward_wall_clock_jump_rewaites_instead_of_firing_early() {
    let schedule = crate::schedule::Schedule::parse("* * * * *").unwrap();
    let scheduled = local(2026, 1, 1, 10, 1);
    let early = local(2026, 1, 1, 9, 31);
    assert!(matches!(
        after_wake(&schedule, Some(scheduled), early),
        AfterWake::Rewait
    ));

    match after_wake(&schedule, Some(scheduled), scheduled) {
        AfterWake::Fire { next, missed } => {
            assert_eq!(next, Some(local(2026, 1, 1, 10, 2)));
            assert!(!missed);
        }
        AfterWake::Rewait => panic!("the scheduled time must fire"),
    }
    match after_wake(
        &schedule,
        Some(scheduled),
        local(2026, 1, 1, 10, 5) + chrono::Duration::seconds(30),
    ) {
        AfterWake::Fire { next, missed } => {
            assert_eq!(next, Some(local(2026, 1, 1, 10, 6)));
            assert!(missed);
        }
        AfterWake::Rewait => panic!("a forward jump must fire once"),
    }
}

#[tokio::test]
async fn startup_uses_its_initial_next_when_the_clock_crosses_it_before_the_task_polls() {
    let (_dir, state) = vault_with_note();
    let start = local(2026, 1, 1, 10, 0)
        + chrono::Duration::seconds(59)
        + chrono::Duration::milliseconds(900);
    let clock = MovableClock::new(start);
    let origin = ScriptedOrigin::new();
    let mut minute_job = job("nightly", "photos", "/unused/remote.toml", Direction::Push);
    minute_job.schedule = "* * * * *".to_string();
    let scheduler = Scheduler::start_with(
        &config_with(vec![minute_job]),
        &state,
        scripted_options(&origin, clock.clock()),
    )
    .unwrap();
    assert_eq!(
        state.jobs().snapshot()[0].next_run,
        Some(local(2026, 1, 1, 10, 1))
    );

    // The task has not polled yet; the wall clock crosses the startup-computed instant first.
    clock.set(local(2026, 1, 1, 10, 1) + chrono::Duration::seconds(1));
    let first = tokio::time::timeout(
        Duration::from_secs(2),
        wait_for(&state, "nightly", "the initial startup run", |status| {
            status.report.is_some() && !status.running
        }),
    )
    .await
    .expect("the startup-computed firing must not be skipped");
    assert_eq!(first.skipped_runs, 0);
    assert_eq!(first.next_run, Some(local(2026, 1, 1, 10, 2)));
    scheduler.shutdown_and_wait(Duration::from_secs(1)).await;
}

#[tokio::test]
async fn a_forward_clock_jump_past_several_firings_runs_once_without_skips() {
    let (_dir, state) = vault_with_note();

    // 100 ms before the next minute, so the task is still waiting when the injected wall clock
    // moves forward and the wait can be made to end "late".
    let start = local(2026, 1, 1, 10, 0)
        + chrono::Duration::seconds(59)
        + chrono::Duration::milliseconds(900);
    let clock = MovableClock::new(start);
    let origin = ScriptedOrigin::new();
    let mut minute_job = job("nightly", "photos", "/unused/remote.toml", Direction::Push);
    minute_job.schedule = "* * * * *".to_string();
    let config = config_with(vec![minute_job]);
    let scheduler =
        Scheduler::start_with(&config, &state, scripted_options(&origin, clock.clock())).unwrap();

    // Let the scheduler task poll once: it computes the first next_run (10:01) and starts
    // waiting before the wall clock jumps.
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        state.jobs().snapshot()[0].next_run,
        Some(local(2026, 1, 1, 10, 1))
    );

    // Simulate suspend/resume or a forward clock jump past 10:01 through 10:05 while the task
    // is waiting for 10:01. On wake it must catch up with one run, not replay each missed
    // firing or count them as skips.
    clock.set(local(2026, 1, 1, 10, 5) + chrono::Duration::seconds(30));
    let first = wait_for(&state, "nightly", "the catch-up run", |status| {
        status.report.is_some() && !status.running
    })
    .await;
    assert_eq!(first.report.as_ref().unwrap().copied, 1);
    // Give the loop a chance to spin if it were going to replay the missed firings.
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    let status = state.jobs().snapshot().remove(0);
    assert_eq!(
        origin.gets.load(Ordering::SeqCst),
        2,
        "missed firings must not burst-fire"
    );
    assert_eq!(origin.puts.load(Ordering::SeqCst), 1);
    assert_eq!(
        status.skipped_runs, 0,
        "firings missed while paused are not overlapping runs"
    );
    assert_eq!(status.next_run, Some(local(2026, 1, 1, 10, 6)));
    scheduler.shutdown_and_wait(Duration::from_secs(1)).await;
}

// --- Clock recheck: forward jumps, backward jumps, overlap and shutdown ---

#[tokio::test]
async fn an_early_forward_jump_during_a_daily_wait_runs_once_soon_after_the_jump() {
    let env = MovableScriptedEnv::start(
        "0 3 * * *",
        local(2026, 1, 1, 3, 0) + chrono::Duration::seconds(30),
        ScriptedOrigin::new(),
        Duration::from_millis(10),
    );
    // The next daily firing is nearly 24 h away, so the scheduler is in a long wait.
    assert_eq!(
        env.state.jobs().snapshot()[0].next_run,
        Some(local(2026, 1, 2, 3, 0))
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(env.origin.gets.load(Ordering::SeqCst), 0);
    assert_eq!(env.origin.puts.load(Ordering::SeqCst), 0);

    env.clock.set(local(2026, 1, 4, 10, 0));
    let status = wait_for(&env.state, "nightly", "the catch-up run", |status| {
        status.report.is_some() && !status.running
    })
    .await;
    assert_eq!(status.skipped_runs, 0);
    assert_eq!(status.next_run, Some(local(2026, 1, 5, 3, 0)));
    assert_eq!(env.origin.puts.load(Ordering::SeqCst), 1);
    assert_eq!(env.origin.gets.load(Ordering::SeqCst), 2);

    // Still exactly one run after many recheck intervals: missed firings are not replayed.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let status = env.state.jobs().snapshot().remove(0);
    assert_eq!(status.skipped_runs, 0);
    assert_eq!(status.next_run, Some(local(2026, 1, 5, 3, 0)));
    assert_eq!(env.origin.puts.load(Ordering::SeqCst), 1);
    assert_eq!(env.origin.gets.load(Ordering::SeqCst), 2);
    env.scheduler
        .shutdown_and_wait(Duration::from_secs(1))
        .await;
}

#[tokio::test]
async fn a_backward_jump_during_a_daily_wait_waits_for_the_original_time() {
    let env = MovableScriptedEnv::start(
        "0 3 * * *",
        local(2026, 1, 1, 3, 0) + chrono::Duration::seconds(30),
        ScriptedOrigin::new(),
        Duration::from_millis(10),
    );
    let scheduled = local(2026, 1, 2, 3, 0);
    assert_eq!(env.state.jobs().snapshot()[0].next_run, Some(scheduled));
    tokio::time::sleep(Duration::from_millis(50)).await;

    env.clock.set(local(2026, 1, 1, 2, 0));
    // Many recheck intervals pass while the clock is behind: still nothing runs and next_run
    // stays put.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let waiting = env.state.jobs().snapshot().remove(0);
    assert_eq!(waiting.next_run, Some(scheduled));
    assert_eq!(waiting.skipped_runs, 0);
    assert_eq!(env.origin.gets.load(Ordering::SeqCst), 0);
    assert_eq!(env.origin.puts.load(Ordering::SeqCst), 0);

    env.clock.set(scheduled);
    let status = wait_for(
        &env.state,
        "nightly",
        "the run at the original time",
        |status| status.report.is_some() && !status.running,
    )
    .await;
    assert_eq!(status.skipped_runs, 0);
    assert_eq!(status.next_run, Some(local(2026, 1, 3, 3, 0)));
    assert_eq!(env.origin.puts.load(Ordering::SeqCst), 1);
    assert_eq!(env.origin.gets.load(Ordering::SeqCst), 2);
    env.scheduler
        .shutdown_and_wait(Duration::from_secs(1))
        .await;
}

#[tokio::test]
async fn a_forward_jump_while_a_run_is_gated_records_one_skip_and_no_overlap() {
    let env = MovableScriptedEnv::start(
        "0 3 * * *",
        local(2026, 1, 1, 3, 0) + chrono::Duration::seconds(30),
        ScriptedOrigin::gated(),
        Duration::from_millis(10),
    );
    let entered = env.origin.entered.clone();
    let gate = env.origin.gate.clone();
    assert!(env.scheduler.trigger("nightly"));
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .expect("the first run should reach the remote origin");
    wait_for(&env.state, "nightly", "running", |status| status.running).await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Jump past the next daily firing while the first run is still blocked at the origin.
    env.clock
        .set(local(2026, 1, 2, 3, 0) + chrono::Duration::seconds(5));
    let skipped = wait_for(&env.state, "nightly", "a recorded skip", |status| {
        status.skipped_runs == 1
    })
    .await;
    assert!(skipped.running);
    assert_eq!(env.origin.gets.load(Ordering::SeqCst), 1);
    assert_eq!(env.origin.puts.load(Ordering::SeqCst), 0);

    gate.notify_one();
    wait_for(&env.state, "nightly", "the first run to finish", |status| {
        status.report.is_some() && !status.running
    })
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let finished = env.state.jobs().snapshot().remove(0);
    assert_eq!(finished.skipped_runs, 1);
    assert_eq!(finished.next_run, Some(local(2026, 1, 3, 3, 0)));
    assert_eq!(env.origin.gets.load(Ordering::SeqCst), 2);
    assert_eq!(env.origin.puts.load(Ordering::SeqCst), 1);
    env.scheduler
        .shutdown_and_wait(Duration::from_secs(1))
        .await;
}

#[tokio::test]
async fn shutdown_during_a_long_wait_with_the_default_recheck_returns_promptly() {
    let env = MovableScriptedEnv::start(
        "0 3 * * *",
        local(2026, 1, 1, 3, 0) + chrono::Duration::seconds(30),
        ScriptedOrigin::new(),
        CLOCK_RECHECK,
    );
    tokio::time::sleep(Duration::from_millis(50)).await;

    let started = tokio::time::Instant::now();
    tokio::time::timeout(
        Duration::from_millis(500),
        env.scheduler.shutdown_and_wait(Duration::from_secs(2)),
    )
    .await
    .expect("shutdown must cancel the long wait immediately, not sleep it out");
    assert!(started.elapsed() < Duration::from_millis(500));
    let status = env.state.jobs().snapshot().remove(0);
    assert!(!status.running);
    assert_eq!(status.skipped_runs, 0);
    assert_eq!(env.origin.gets.load(Ordering::SeqCst), 0);
    assert_eq!(env.origin.puts.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn shutdown_waits_for_a_running_job_to_reach_a_safe_point() {
    let dir = tempfile::tempdir().unwrap();
    let vault_root = dir.path().join("vault");
    std::fs::create_dir_all(&vault_root).unwrap();
    std::fs::write(vault_root.join("notes.txt"), b"hello").unwrap();
    let state = state_with(vec![fs_vault("photos", &vault_root)]);
    let origin = ScriptedOrigin::gated();
    let entered = origin.entered.clone();
    let gate = origin.gate.clone();
    let (scheduler, _origin) = start_scripted(&state, origin).unwrap();

    assert!(scheduler.trigger("nightly"));
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .expect("the run should reach the remote origin");
    wait_for(&state, "nightly", "running", |s| s.running).await;

    scheduler.switch().begin();
    let mut shutdown = tokio::spawn(async move {
        scheduler.shutdown_and_wait(Duration::from_secs(2)).await;
    });

    // Shutdown must still be waiting while the sync is blocked.
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut shutdown)
            .await
            .is_err(),
        "shutdown returned before the running job reached its safe point"
    );

    gate.notify_one();
    tokio::time::timeout(Duration::from_secs(2), shutdown)
        .await
        .expect("shutdown should finish once the job does")
        .unwrap();
    let status = wait_for(&state, "nightly", "the completed run", |status| {
        status.report.is_some() && !status.running
    })
    .await;
    assert_eq!(status.report.as_ref().unwrap().copied, 1);
}

#[tokio::test]
async fn no_new_run_starts_once_shutdown_begins() {
    let dir = tempfile::tempdir().unwrap();
    let vault_root = dir.path().join("vault");
    std::fs::create_dir_all(&vault_root).unwrap();
    std::fs::write(vault_root.join("notes.txt"), b"hello").unwrap();
    let state = state_with(vec![fs_vault("photos", &vault_root)]);
    let origin = ScriptedOrigin::gated();
    let entered = origin.entered.clone();
    let gate = origin.gate.clone();
    let (scheduler, origin) = start_scripted(&state, origin).unwrap();

    assert!(scheduler.trigger("nightly"));
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .expect("the run should reach the remote origin");

    scheduler.switch().begin();
    gate.notify_one();
    wait_for(&state, "nightly", "the run to finish", |status| {
        status.report.is_some() && !status.running
    })
    .await;
    // Firing after shutdown began must not start another sync (either the scheduler task
    // has already exited, or the biased shutdown branch wins before the trigger).
    let _ = scheduler.trigger("nightly");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(origin.gets.load(Ordering::SeqCst), 2);
    scheduler
        .shutdown_and_wait(Duration::from_millis(200))
        .await;
}

#[tokio::test]
async fn a_job_overrunning_the_grace_deadline_does_not_hang_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let vault_root = dir.path().join("vault");
    std::fs::create_dir_all(&vault_root).unwrap();
    std::fs::write(vault_root.join("notes.txt"), b"hello").unwrap();
    let state = state_with(vec![fs_vault("photos", &vault_root)]);
    let origin = ScriptedOrigin::gated();
    let entered = origin.entered.clone();
    let gate = origin.gate.clone();
    let (scheduler, _origin) = start_scripted(&state, origin).unwrap();

    assert!(scheduler.trigger("nightly"));
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .expect("the run should reach the remote origin");
    scheduler.switch().begin();

    let started = tokio::time::Instant::now();
    scheduler
        .shutdown_and_wait(Duration::from_millis(100))
        .await;
    let waited = started.elapsed();
    assert!(waited >= Duration::from_millis(100), "{waited:?}");
    assert!(waited < Duration::from_secs(2), "{waited:?}");

    // Let the leftover run finish so the test leaves nothing blocked behind.
    gate.notify_one();
    tokio::time::sleep(Duration::from_millis(20)).await;
}

// --- Startup validation ---

#[tokio::test]
async fn an_unknown_vault_name_stops_startup_and_names_the_job() {
    let dir = tempfile::tempdir().unwrap();
    let vault_root = dir.path().join("vault");
    std::fs::create_dir_all(&vault_root).unwrap();
    let state = state_with(vec![fs_vault("photos", &vault_root)]);
    let config = config_with(vec![job(
        "nightly",
        "missing",
        "/unused/remote.toml",
        Direction::Push,
    )]);

    let error = match Scheduler::start_with(&config, &state, fast_options()) {
        Ok(_) => panic!("an unknown vault should fail startup"),
        Err(error) => format!("{error:#}"),
    };

    assert!(error.contains("nightly"), "{error}");
    assert!(error.contains("missing"), "{error}");
    assert!(error.contains("photos"), "{error}");
    assert!(state.jobs().snapshot().is_empty());
}

#[tokio::test]
async fn a_missing_remote_config_stops_startup_before_any_job_is_registered() {
    let dir = tempfile::tempdir().unwrap();
    let vault_root = dir.path().join("vault");
    std::fs::create_dir_all(&vault_root).unwrap();
    let state = state_with(vec![fs_vault("photos", &vault_root)]);
    let missing = dir.path().join("missing-origin.toml");
    let config = config_with(vec![job("nightly", "photos", &missing, Direction::Push)]);

    let error = match Scheduler::start_with(&config, &state, fast_options()) {
        Ok(_) => panic!("a missing remote config should fail startup"),
        Err(error) => format!("{error:#}"),
    };

    assert!(error.contains("nightly"), "{error}");
    assert!(error.contains("missing-origin.toml"), "{error}");
    assert!(state.jobs().snapshot().is_empty());
}

#[tokio::test]
async fn an_invalid_remote_config_stops_startup_and_names_the_job() {
    let dir = tempfile::tempdir().unwrap();
    let vault_root = dir.path().join("vault");
    std::fs::create_dir_all(&vault_root).unwrap();
    let bad = dir.path().join("bad-origin.toml");
    std::fs::write(&bad, "type = \"fs\"\nroot = 123\n").unwrap();
    let state = state_with(vec![fs_vault("photos", &vault_root)]);
    let config = config_with(vec![job("nightly", "photos", &bad, Direction::Push)]);

    let error = match Scheduler::start_with(&config, &state, fast_options()) {
        Ok(_) => panic!("a malformed remote config should fail startup"),
        Err(error) => format!("{error:#}"),
    };

    assert!(error.contains("nightly"), "{error}");
    assert!(error.contains("bad-origin.toml"), "{error}");
}

#[tokio::test]
async fn two_jobs_on_one_vault_are_allowed_with_a_warning() {
    let dir = tempfile::tempdir().unwrap();
    let vault_root = dir.path().join("vault");
    let remote_root = dir.path().join("remote");
    std::fs::create_dir_all(&vault_root).unwrap();
    std::fs::create_dir_all(&remote_root).unwrap();
    let remote = write_fs_remote(dir.path(), "remote.toml", &remote_root);
    let state = state_with(vec![fs_vault("photos", &vault_root)]);
    let config = config_with(vec![
        job("push-photos", "photos", &remote, Direction::Push),
        job("pull-photos", "photos", &remote, Direction::Pull),
    ]);

    let logs = logs_of(|| {
        let scheduler = Scheduler::start_with(&config, &state, fast_options()).unwrap();
        // The scheduler task sleeps until 03:00; dropping the scheduler ends it.
        drop(scheduler);
    });

    assert!(logs.contains("not coordinated"), "{logs}");
    assert_eq!(state.jobs().snapshot().len(), 2);
}

// --- Log capture helper (for the synchronous startup warning) ---

#[derive(Clone, Default)]
struct Captured(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
    type Writer = Captured;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

fn logs_of(f: impl FnOnce()) -> String {
    let captured = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(captured.clone())
        .with_ansi(false)
        .finish();
    tracing::subscriber::with_default(subscriber, f);
    String::from_utf8(captured.0.lock().unwrap().clone()).unwrap()
}
