//! The daemon's scheduler: one tokio task per `[[jobs]]` entry, driving periodic `push`/`pull`
//! through [`Vault::push_with`] and [`Vault::pull_with`].
//!
//! # Design decisions
//!
//! - **One scheduler task per job**, waiting on that job's cron schedule (see [`Schedule`] for
//!   the local-time, 5-field rules) and on shutdown. A firing splits the actual sync into a
//!   short child task so the scheduler task can keep observing the schedule while a sync is
//!   running: if the next firing arrives first, it is skipped and recorded instead of starting
//!   a second sync (see [`JobBoard::try_begin_run`]).
//! - **Remote origin built once at startup.** Each `remote` config file is read and its origin
//!   built before the daemon binds, alongside `[tls]` and the vaults directory, so a missing or
//!   malformed remote stops startup instead of failing on the first scheduled run. A consequence
//!   is that anything the remote reads at build time is read once: `token_env`/`key_env`
//!   environment variables, and `token_file`/`key_file` contents, stay as they were at startup
//!   until the daemon restarts (SIGHUP only reloads the TLS certificate).
//! - **Retries.** A failed sync is retried up to three attempts in total with exponential
//!   backoff between them: 1 s after the first failure, then 2 s after the second. The policy is
//!   in [`RetryPolicy`] and tests replace the base delay with milliseconds. Conflicts are not
//!   failures: they are reported and never auto-resolved; `force = true` is the only way to
//!   overwrite, and only when configured. After the last failed attempt the job is marked
//!   `failed` until its next scheduled run; a later success clears the error.
//! - **No overlap.** Within one job, a firing that arrives while its previous sync is still
//!   running is skipped, logged at `warn`, and counted in `skipped_runs`. If the machine was
//!   suspended or its clock jumped forward past several firings, the loop clamps `next` to the
//!   first occurrence after `now`, runs at most once, and logs the missed firings once; they
//!   are not counted as skipped runs. A long wait re-reads the wall clock at least every
//!   [`CLOCK_RECHECK`] (30 s), so that catch-up starts within about 30 s of waking or of the
//!   jump instead of waiting out the original monotonic sleep. Two different jobs targeting the
//!   same vault are independent: there is no cross-job lock, so they can run at the same time
//!   (a startup warning points out shared vaults). Operators should avoid overlapping schedules,
//!   especially with opposite directions on one vault.
//! - **`read_only` does not stop jobs.** `read_only` refuses writes from the HTTP API
//!   (`AppState::ensure_writable`). Jobs are operator-defined config, so they run even when the
//!   daemon is read-only — including `pull`, which writes into the served vault's files.
//! - **Shutdown.** Ctrl-C signals `ShutdownSwitch`; no new run starts after that. A run that is
//!   already in progress finishes normally (its sync reaches a safe point; retries stop between
//!   attempts), and the scheduler waits for it within the same [`crate::server::SHUTDOWN_GRACE`]
//!   deadline the HTTP server uses. If a sync overruns the grace period the daemon exits anyway,
//!   logging that a job was still running.

use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, Local};
use nimbus_vault::{
    config::OriginConfig,
    origin::Origin,
    vault::{SyncOptions, SyncReport, Vault},
};
use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
};
use tracing::{error, info, warn};

use crate::{
    config::{Config, Direction, validate_jobs},
    job::{JobBoard, JobReport, JobStatus},
    schedule::Schedule,
    state::AppState,
};

/// Clock used for computing next runs and stamping status times. Production uses
/// [`Local::now`]; tests can inject a fixed clock so next-run values are deterministic.
pub(crate) type Clock = Arc<dyn Fn() -> DateTime<Local> + Send + Sync>;

/// How often a waiting scheduler re-reads the wall clock while sleeping toward `next`.
///
/// Cron times are wall-clock instants, but `tokio::time::sleep` is driven by the monotonic
/// clock: it ignores wall-clock jumps and does not advance while a Linux machine is
/// suspended. Sleeping the whole remaining delay in one timer would therefore delay a
/// catch-up run after a jump or resume for the rest of that delay (up to a whole day for a
/// daily job). Waking every 30 s bounds that catch-up latency after a jump or wake, while
/// costing only one cheap clock read and timer re-arm per job every 30 s; reacting faster
/// would multiply idle wakeups for little practical gain.
pub(crate) const CLOCK_RECHECK: Duration = Duration::from_secs(30);

/// How a failed sync is retried: up to `max_attempts` attempts in total, waiting
/// `base_delay * 2^(failed_attempt - 1)` between them (so with the defaults, after the first
/// failure wait 1 s, after the second wait 2 s, then give up).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RetryPolicy {
    pub max_attempts: u32,
    pub base_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        RetryPolicy {
            max_attempts: 3,
            base_delay: Duration::from_secs(1),
        }
    }
}

impl RetryPolicy {
    /// The delay before the next attempt, after `failed_attempt` (1-based) just failed.
    fn delay_after_failure(&self, failed_attempt: u32) -> Duration {
        let exponent = failed_attempt.saturating_sub(1).min(31);
        self.base_delay.saturating_mul(1u32 << exponent)
    }
}

/// Internal knobs for [`Scheduler::start_with`]: production uses the defaults, tests shrink the
/// backoff and inject a clock so no test waits on a real cron minute or a second-long sleep.
#[derive(Clone)]
pub(crate) struct SchedulerOptions {
    pub retry: RetryPolicy,
    pub clock: Clock,
    /// Longest single sleep while waiting for `next` before re-reading the wall clock; see
    /// [`CLOCK_RECHECK`]. Tests shrink it so clock jumps are noticed in milliseconds.
    pub recheck: Duration,
    /// Test seam: replaces opening the job's `remote` file with a caller-supplied origin, so
    /// scheduler tests can use a blocking or scripted origin instead of real filesystem timing.
    #[cfg(test)]
    pub replace_remote: Option<RemoteOpener>,
}

/// Opens one configured job's remote origin; see [`SchedulerOptions::replace_remote`].
#[cfg(test)]
pub(crate) type RemoteOpener =
    Arc<dyn Fn(&crate::config::JobConfig) -> Result<Box<dyn Origin>> + Send + Sync>;

impl Default for SchedulerOptions {
    fn default() -> Self {
        SchedulerOptions {
            retry: RetryPolicy::default(),
            clock: Arc::new(Local::now),
            recheck: CLOCK_RECHECK,
            #[cfg(test)]
            replace_remote: None,
        }
    }
}

/// Signals the scheduler to stop scheduling and records when shutdown began, so the server's
/// HTTP grace and the scheduler's job grace share one deadline. Cloning gives another handle
/// to the same switch.
#[derive(Clone)]
pub struct ShutdownSwitch {
    stop: watch::Sender<bool>,
    started: Arc<OnceLock<tokio::time::Instant>>,
}

impl ShutdownSwitch {
    /// Begins shutdown: no job may start a new run from here on, and a running job stops
    /// retrying between attempts. Idempotent; the first call records the grace start time.
    pub fn begin(&self) {
        let _ = self.started.set(tokio::time::Instant::now());
        self.stop.send_replace(true);
    }

    fn subscribe(&self) -> watch::Receiver<bool> {
        self.stop.subscribe()
    }

    fn elapsed(&self) -> Duration {
        self.started
            .get()
            .map(tokio::time::Instant::elapsed)
            .unwrap_or_default()
    }
}

/// Running scheduler: owns the per-job tasks and the shutdown switch.
pub struct Scheduler {
    switch: ShutdownSwitch,
    tasks: Vec<JoinHandle<()>>,
    /// Per-job manual trigger senders, kept open for the scheduler's lifetime and dropped on
    /// shutdown. Production never sends on them; tests use [`Scheduler::trigger`] to fire a
    /// job immediately instead of waiting for a real cron minute.
    triggers: HashMap<String, mpsc::UnboundedSender<()>>,
}

impl Scheduler {
    /// Validates the configured jobs and starts one task per job. Called before the listener is
    /// bound so a bad schedule, unknown vault or broken remote config fails startup.
    pub fn start(config: &Config, state: &AppState) -> Result<Self> {
        Self::start_with(config, state, SchedulerOptions::default())
    }

    /// [`Scheduler::start`] with explicit retry/clock settings, for tests.
    pub(crate) fn start_with(
        config: &Config,
        state: &AppState,
        options: SchedulerOptions,
    ) -> Result<Self> {
        let prepared = prepare_jobs(config, state, &options)?;
        let board = state.jobs().clone();
        let switch = ShutdownSwitch {
            stop: watch::channel(false).0,
            started: Arc::new(OnceLock::new()),
        };
        let mut tasks = Vec::with_capacity(prepared.len());
        let mut triggers = HashMap::with_capacity(prepared.len());

        for job in prepared {
            let next = job.schedule.next_after(&(options.clock)());
            let status = JobStatus::new(
                job.name.clone(),
                job.vault.get_name().clone(),
                job.direction,
                job.schedule.expression().to_string(),
                job.force,
                next,
            );
            let index = board.register(status);
            info!(
                job = %job.name,
                vault = %job.vault.get_name(),
                direction = %job.direction,
                schedule = job.schedule.expression(),
                force = job.force,
                next_run = ?next,
                "scheduled sync job"
            );

            let runtime = Arc::new(JobRuntime {
                index,
                name: job.name,
                vault: job.vault,
                remote: job.remote,
                direction: job.direction,
                force: job.force,
                schedule: job.schedule,
                retry: options.retry,
                clock: options.clock.clone(),
                recheck: options.recheck,
            });
            let (trigger_tx, trigger_rx) = mpsc::unbounded_channel();
            triggers.insert(runtime.name.clone(), trigger_tx);
            tasks.push(tokio::spawn(run_schedule(
                runtime,
                board.clone(),
                switch.subscribe(),
                trigger_rx,
                next,
            )));
        }

        Ok(Scheduler {
            switch,
            tasks,
            triggers,
        })
    }

    /// A cloneable handle for the shutdown future passed to the HTTP/HTTPS server, so Ctrl-C
    /// stops the scheduler at the same moment the server stops accepting connections.
    pub fn switch(&self) -> ShutdownSwitch {
        self.switch.clone()
    }

    /// Fires `name` immediately through the normal no-overlap/retry path. Tests use this
    /// instead of waiting for a real schedule; it is not exposed over HTTP. Returns `false`
    /// once the job's scheduler task has stopped (for example after shutdown), so a test can
    /// assert no run is left to start.
    #[cfg(test)]
    pub(crate) fn trigger(&self, name: &str) -> bool {
        self.triggers
            .get(name)
            .is_some_and(|sender| sender.send(()).is_ok())
    }

    /// Signals shutdown and waits for every job task to reach a safe point, bounded by `grace`
    /// measured from the moment shutdown began (including time the HTTP server already spent
    /// draining requests). A job that overruns the deadline is left running and logged; the
    /// process exits when `main` returns.
    pub async fn shutdown_and_wait(self, grace: Duration) {
        let Scheduler {
            switch,
            tasks,
            triggers,
        } = self;
        switch.begin();
        // Dropping the senders means tasks waiting on a trigger see the channel close as well
        // as the shutdown watch; shutdown is already set, so they stop promptly.
        drop(triggers);

        let remaining = grace.saturating_sub(switch.elapsed());
        let wait = async {
            for task in tasks {
                let _ = task.await;
            }
        };
        if tokio::time::timeout(remaining, wait).await.is_err() {
            warn!(
                "shutdown grace period of {}s expired with a sync job still running; exiting anyway",
                grace.as_secs()
            );
        }
    }
}

/// A validated job ready to be spawned.
struct PreparedJob {
    name: String,
    vault: Arc<Vault>,
    remote: Box<dyn Origin>,
    direction: Direction,
    schedule: Schedule,
    force: bool,
}

/// Validates every job and builds its remote origin before anything is registered or spawned,
/// so a failure in a later job doesn't leave earlier jobs running or partial status behind.
fn prepare_jobs(
    config: &Config,
    state: &AppState,
    options: &SchedulerOptions,
) -> Result<Vec<PreparedJob>> {
    #[cfg(not(test))]
    let _ = options;
    // `Config::merge` already validated names and schedules, but a `Config` built directly can
    // reach here too; checking again keeps the scheduler correct on its own.
    validate_jobs(&config.jobs)?;
    let mut prepared = Vec::with_capacity(config.jobs.len());
    let mut vault_owners: HashMap<&str, &str> = HashMap::new();

    for job in &config.jobs {
        let direction = Direction::parse(&job.direction)
            .with_context(|| format!("job '{}': invalid `direction`", job.name))?;
        let schedule = Schedule::parse(&job.schedule)
            .with_context(|| format!("job '{}': invalid `schedule`", job.name))?;
        let vault = state.shared_vault(&job.vault).ok_or_else(|| {
            let served = state.vault_names();
            let hint = if served.is_empty() {
                "no vaults are being served".to_string()
            } else {
                format!("served vaults: {}", served.join(", "))
            };
            anyhow!(
                "job '{}': no vault named '{}' is served — {hint}",
                job.name,
                job.vault
            )
        })?;
        if let Some(previous) = vault_owners.insert(&job.vault, &job.name) {
            warn!(
                vault = %job.vault,
                jobs = format!("'{previous}' and '{}'", job.name),
                "two scheduled jobs target the same vault; their runs are not coordinated and may overlap"
            );
        }
        #[cfg(test)]
        let remote = match &options.replace_remote {
            Some(open) => open(job)
                .with_context(|| format!("job '{}': building its remote origin", job.name))?,
            None => open_remote_file(job)?,
        };
        #[cfg(not(test))]
        let remote = open_remote_file(job)?;
        prepared.push(PreparedJob {
            name: job.name.clone(),
            vault,
            remote,
            direction,
            schedule,
            force: job.force,
        });
    }
    Ok(prepared)
}

/// Opens the job's remote origin config, naming the job and path in any error.
fn open_remote_file(job: &crate::config::JobConfig) -> Result<Box<dyn Origin>> {
    OriginConfig::from_file(job.remote.clone()).with_context(|| {
        format!(
            "job '{}': loading remote origin config {}",
            job.name,
            job.remote.display()
        )
    })
}

/// A job's immutable runtime data, shared between its scheduler task and each run task.
struct JobRuntime {
    index: usize,
    name: String,
    vault: Arc<Vault>,
    remote: Box<dyn Origin>,
    direction: Direction,
    force: bool,
    schedule: Schedule,
    retry: RetryPolicy,
    clock: Clock,
    recheck: Duration,
}

impl JobRuntime {
    /// One sync attempt against the vault's configured root. The daemon vault's root id is
    /// opaque for some origins, so it comes from the vault itself rather than assuming `/`.
    async fn sync_once(&self) -> Result<SyncReport> {
        let root = self.vault.get_id();
        let options = SyncOptions { force: self.force };
        match self.direction {
            Direction::Push => self
                .vault
                .push_with(&root, self.remote.as_ref(), options)
                .await
                .context("push failed"),
            Direction::Pull => self
                .vault
                .pull_with(&root, self.remote.as_ref(), options)
                .await
                .context("pull failed"),
        }
    }
}

/// Waits until `next` (if any) in local time; with no next match it waits forever, so the
/// loop still responds to shutdown and triggers.
///
/// Sleeps in slices of at most `recheck` and re-reads the wall clock after each one, because a
/// single monotonic sleep would miss clock jumps and time spent suspended (see
/// [`CLOCK_RECHECK`]). It returns once `now >= at`, at most one slice after the clock got there.
/// Shutdown and manual triggers don't wait for a slice to end: `run_schedule` drops this future
/// in its `select!`. If the clock moves backward between the last read here and the one
/// `after_wake` is given, its `Rewait` outcome still prevents an early firing.
async fn wait_until(next: Option<DateTime<Local>>, clock: Clock, recheck: Duration) {
    let Some(at) = next else {
        std::future::pending::<()>().await;
        return;
    };
    loop {
        let remaining = match at.signed_duration_since(clock()).to_std() {
            Ok(remaining) if !remaining.is_zero() => remaining,
            // Negative (already due) or zero: the instant has arrived.
            Ok(_) | Err(_) => return,
        };
        tokio::time::sleep(remaining.min(recheck)).await;
    }
}

/// Resolves once the scheduler's shutdown watch is set, or its sender is dropped (also treated
/// as a request to stop).
async fn shutdown_requested(stop: &mut watch::Receiver<bool>) {
    if *stop.borrow() {
        return;
    }
    let _ = stop.wait_for(|requested| *requested).await;
}

/// What a timed wake should do after comparing the wall clock with the scheduled instant.
enum AfterWake {
    /// The wall clock moved backwards while waiting. Do not fire early: wait for the same
    /// scheduled wall-clock instant again.
    Rewait,
    /// The scheduled instant has arrived (or passed); fire once and advance to `next`.
    Fire {
        next: Option<DateTime<Local>>,
        missed: bool,
    },
}

/// Decides whether a timed wake fires. A forward clock jump or suspend past one or more
/// occurrences fires once and clamps `next` to the first occurrence after `now`, logging the
/// missed firings once; a backward jump re-waits for the original scheduled time.
fn after_wake(
    schedule: &Schedule,
    scheduled: Option<DateTime<Local>>,
    now: DateTime<Local>,
) -> AfterWake {
    let Some(scheduled) = scheduled else {
        return AfterWake::Fire {
            next: None,
            missed: false,
        };
    };
    if now < scheduled {
        return AfterWake::Rewait;
    }
    let next_if_on_time = schedule.next_after(&scheduled);
    let next_from_now = schedule.next_after(&now);
    AfterWake::Fire {
        next: next_from_now,
        missed: next_from_now != next_if_on_time,
    }
}

/// The scheduling loop for one job: waits for its next cron firing (or a test trigger), skips a
/// firing when the previous sync is still running, and learns about shutdown without waiting
/// for a long-running sync.
async fn run_schedule(
    runtime: Arc<JobRuntime>,
    board: JobBoard,
    stop: watch::Receiver<bool>,
    mut trigger: mpsc::UnboundedReceiver<()>,
    initial_next: Option<DateTime<Local>>,
) {
    let mut next = initial_next;
    board.set_next_run(runtime.index, next);
    let mut running: Option<JoinHandle<()>> = None;

    loop {
        // Reap a finished run handle so a long-lived daemon doesn't accumulate finished tasks.
        if running.as_ref().is_some_and(JoinHandle::is_finished)
            && let Some(handle) = running.take()
        {
            let _ = handle.await;
        }

        // A separate receiver clone for the select future so the branch bodies can still read
        // or clone `stop` after the future is dropped.
        let mut stop_select = stop.clone();
        let wait = wait_until(next, runtime.clock.clone(), runtime.recheck);
        tokio::pin!(wait);
        tokio::select! {
            biased;
            () = shutdown_requested(&mut stop_select) => break,
            maybe = trigger.recv() => match maybe {
                Some(()) => {
                    if *stop.borrow() {
                        break;
                    }
                    fire(&runtime, &board, &mut running, stop.clone()).await;
                }
                // The Scheduler was dropped without shutdown_and_wait; stop scheduling.
                None => break,
            },
            () = &mut wait => {
                if *stop.borrow() {
                    break;
                }
                // Advance past the scheduled time we woke for, but never replay missed
                // occurrences: if the system was suspended or the wall clock jumped forward
                // past several firings, clamp `next` to the first occurrence strictly after
                // now, run at most once, and note the missed firings in a single log line.
                // Without the clamp the loop would wake immediately for each past time and
                // count them all as skipped_runs even though nothing overlapped. A backward
                // clock jump instead re-waits without firing early.
                match after_wake(&runtime.schedule, next, (runtime.clock)()) {
                    AfterWake::Rewait => continue,
                    AfterWake::Fire {
                        next: new_next,
                        missed,
                    } => {
                        if missed {
                            warn!(
                                job = %runtime.name,
                                "missed one or more scheduled runs while paused or after a clock jump; running once and resuming at the next scheduled time"
                            );
                        }
                        next = new_next;
                        board.set_next_run(runtime.index, next);
                    }
                }
                fire(&runtime, &board, &mut running, stop.clone()).await;
            }
        }
    }

    // Shutdown: wait for a run already in progress to reach its safe point. It is not
    // cancelled mid-sync; its own retry loop stops before any further attempt.
    if let Some(handle) = running {
        let _ = handle.await;
    }
}

/// Starts a run if the job is idle, or records a skip if a run is still in progress. The
/// running flag and the check live under the board lock, so two runs for one job can never
/// overlap even if a trigger and the timer race.
async fn fire(
    runtime: &Arc<JobRuntime>,
    board: &JobBoard,
    running: &mut Option<JoinHandle<()>>,
    stop: watch::Receiver<bool>,
) {
    if *stop.borrow() {
        return;
    }
    let started = (runtime.clock)();
    if !board.try_begin_run(runtime.index, started) {
        board.record_skip(runtime.index);
        warn!(
            job = %runtime.name,
            "skipping a scheduled run: the previous run is still in progress"
        );
        return;
    }
    // The job reports not running, so any previous run has already updated the board and is
    // just returning; await it so no stray task is left behind before the next one starts.
    if let Some(previous) = running.take() {
        let _ = previous.await;
    }
    let handle = tokio::spawn(run_job(runtime.clone(), board.clone(), stop));
    *running = Some(handle);
}

/// Clears the job's running flag if the run task unwinds without reaching one of the normal
/// outcome branches (for example an origin implementation panics). Without it the job would
/// report `running = true` forever and every later firing would be skipped.
struct RunGuard {
    index: usize,
    name: String,
    board: JobBoard,
    clock: Clock,
    started: std::time::Instant,
    armed: bool,
}

impl RunGuard {
    fn new(runtime: &JobRuntime, board: JobBoard, started: std::time::Instant) -> Self {
        RunGuard {
            index: runtime.index,
            name: runtime.name.clone(),
            board,
            clock: runtime.clock.clone(),
            started,
            armed: true,
        }
    }

    /// Called once the run's final state has been written to the board, so dropping the guard
    /// is a no-op instead of overwriting that outcome.
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let finished = (self.clock)();
        let duration_ms = self.started.elapsed().as_millis().min(u64::MAX as u128) as u64;
        error!(
            job = %self.name,
            "sync run stopped unexpectedly (panic or unwind); marking the job failed"
        );
        self.board.finish_failure(
            self.index,
            "sync run stopped unexpectedly".to_string(),
            finished,
            duration_ms,
        );
    }
}

/// Executes one run (with retries) and writes its outcome into the job board.
async fn run_job(runtime: Arc<JobRuntime>, board: JobBoard, mut stop: watch::Receiver<bool>) {
    let monotonic = std::time::Instant::now();
    let mut guard = RunGuard::new(&runtime, board.clone(), monotonic);
    let sync_runtime = runtime.clone();
    let outcome = run_with_retry(&runtime.name, runtime.retry, &mut stop, move || {
        let runtime = sync_runtime.clone();
        let future: SyncFuture = Box::pin(async move { runtime.sync_once().await });
        future
    })
    .await;

    let finished = (runtime.clock)();
    let duration_ms = monotonic.elapsed().as_millis().min(u64::MAX as u128) as u64;
    match outcome {
        RetryOutcome::Succeeded(report) => {
            let report: JobReport = report.into();
            info!(
                job = %runtime.name,
                copied = report.copied,
                unchanged = report.unchanged,
                conflicts = report.conflicts.len(),
                "sync finished"
            );
            for conflict in &report.conflicts {
                warn!(
                    job = %runtime.name,
                    id = %conflict.id,
                    reason = %conflict.reason,
                    can_force = conflict.can_force,
                    "sync conflict left untouched"
                );
            }
            board.finish_success(runtime.index, report, finished, duration_ms);
            guard.disarm();
        }
        RetryOutcome::Failed { error, attempts } => {
            error!(
                job = %runtime.name,
                attempts,
                error = %error,
                "sync failed after all attempts"
            );
            board.finish_failure(runtime.index, error, finished, duration_ms);
            guard.disarm();
        }
        RetryOutcome::Stopped { error, attempts } => {
            if attempts == 0 {
                warn!(
                    job = %runtime.name,
                    "shutdown began before the sync attempt started; skipping this run"
                );
                board.cancel_run(runtime.index);
            } else {
                warn!(
                    job = %runtime.name,
                    attempts,
                    error = %error,
                    "shutdown began; not retrying the failed sync"
                );
                board.finish_failure(runtime.index, error, finished, duration_ms);
            }
            guard.disarm();
        }
    }
}

/// A boxed sync future; boxed so the retry loop can be tested with an ordinary closure
/// without tying its type to [`JobRuntime`].
type SyncFuture = Pin<Box<dyn Future<Output = Result<SyncReport>> + Send>>;

/// What [`run_with_retry`] ended with.
#[derive(Debug)]
enum RetryOutcome {
    Succeeded(SyncReport),
    Failed {
        error: String,
        attempts: u32,
    },
    /// A failed attempt whose retry wait was interrupted by shutdown; no further attempt was
    /// started.
    Stopped {
        error: String,
        attempts: u32,
    },
}

/// Runs `operation` up to `policy.max_attempts` times with exponential backoff, stopping early
/// if shutdown begins before the next attempt. Each attempt is logged; conflicts are not
/// errors and are returned as a successful report.
async fn run_with_retry(
    job: &str,
    policy: RetryPolicy,
    stop: &mut watch::Receiver<bool>,
    mut operation: impl FnMut() -> SyncFuture,
) -> RetryOutcome {
    let max_attempts = policy.max_attempts.max(1);
    let mut attempt = 1;
    loop {
        // Shutdown can land between the scheduler's check and this task's first poll, or
        // between the backoff sleep finishing and the next loop turn. Never begin an attempt
        // after it.
        if *stop.borrow() {
            return RetryOutcome::Stopped {
                error: "shutdown began before the next sync attempt".to_string(),
                attempts: attempt - 1,
            };
        }
        info!(job, attempt, max_attempts, "sync attempt starting");
        match operation().await {
            Ok(report) => return RetryOutcome::Succeeded(report),
            Err(error) => {
                let message = format!("{error:#}");
                warn!(job, attempt, error = %message, "sync attempt failed");
                if attempt >= max_attempts {
                    return RetryOutcome::Failed {
                        error: message,
                        attempts: attempt,
                    };
                }
                if *stop.borrow() {
                    return RetryOutcome::Stopped {
                        error: message,
                        attempts: attempt,
                    };
                }
                let delay = policy.delay_after_failure(attempt);
                warn!(
                    job,
                    attempt,
                    delay_ms = delay.as_millis().min(u64::MAX as u128) as u64,
                    "retrying sync after backoff"
                );
                let mut stop_select = stop.clone();
                tokio::select! {
                    () = tokio::time::sleep(delay) => {}
                    () = shutdown_requested(&mut stop_select) => {
                        return RetryOutcome::Stopped {
                            error: message,
                            attempts: attempt,
                        };
                    }
                }
                attempt += 1;
            }
        }
    }
}

#[cfg(test)]
#[path = "tests/scheduler.rs"]
mod tests;
