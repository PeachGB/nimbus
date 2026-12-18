//! The nimbus-core session behind the window, and the async calls the GUI makes on it.
//!
//! Every call here is a plain future that runs on the tokio runtime ([`crate::runtime`]), never
//! on the UI thread, and answers with a [`Report`]: where the session is now and what's there,
//! taken under the same lock as the call itself so the two can't disagree. The GUI never holds
//! the lock while drawing; it draws from the last report it was handed.
//!
//! nimbus-core keeps one position (a vault and a folder), while the window can show several
//! browser tabs. So every listing names its destination ([`Session::goto`]) rather than moving
//! from wherever the session happens to be, and on the way out the session is moved to the
//! focused tab before it's saved, so the CLI and the next start pick up from there.

use nimbus_core::app::{App as NimbusApp, AppHandle, VaultRef};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::time::Instant;

mod open;
mod preview;
pub use preview::{PREVIEW_LIMIT, Preview};
mod steps;
mod sync;
mod vaults;

pub use steps::{ProgressBatch, StepOutput};
pub use sync::{SyncBindings, SyncOutcome};
pub use vaults::VaultChange;

use crate::browser::{Entry, Item, Location};
use crate::editing::{Check, OpenedFile};
use crate::notice::Failure;

/// How long [`Session::close_out`] waits for a call in progress to finish before giving up.
pub const SAVE_WAIT: Duration = Duration::from_secs(3);

/// How long the last try at saving waits, when the user closes again after a save that found
/// a vault busy: long enough for a call that was finishing anyway, short enough that closing
/// still feels immediate.
pub const FINAL_SAVE_WAIT: Duration = Duration::from_secs(1);

/// A shared handle on the session. Cheap to clone into each task.
///
/// Positional calls (navigate, refresh, save) take the session lock in the order they were made,
/// while vault reads and transfer steps go through [`Self::app`] ([`AppHandle`]) without taking
/// that lock. That lets a browser tab list, navigate or preview a file while another tab's
/// transfer is running, without any vault logic moving into the GUI. `app` is replaced once by
/// [`Session::start`] after it swaps in the initialised `App`, so it stays the handle of the
/// same core session as `state.app`.
#[derive(Clone, Debug)]
pub struct Session {
    state: Arc<Mutex<State>>,
    app: Arc<RwLock<AppHandle>>,
    /// The private directory opened files are copied into (see [`Session::open`]), made on
    /// first use. Outside the session's lock, so it can be let go of on the way out even while
    /// a vault call is stuck.
    scratch: Arc<std::sync::Mutex<Scratch>>,
}

#[derive(Debug, Default)]
struct Scratch {
    dir: Option<tempfile::TempDir>,
    pinned: bool,
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if self.pinned
            && let Some(dir) = self.dir.take()
        {
            let _ = dir.keep();
        }
    }
}

#[derive(Debug)]
struct State {
    app: NimbusApp,
    /// Whether [`Session::start`] got a real session from `App::init`. Until it does, the
    /// session is an empty stand-in, and saving it would overwrite the user's real one.
    started: bool,
    /// The location at the session's current position with the vault registration captured
    /// when it was entered, so refreshing lists that registration rather than a later vault that
    /// reuses the name. Kept even if the core session clears its position when a vault is
    /// forgotten, so a stale refresh can still be explained.
    position: Option<Location>,
}

/// What [`Session::close_out`] did: each last edit check, and whether the session was saved.
#[derive(Debug, Clone)]
pub struct Closed {
    pub checks: Vec<(u64, Check)>,
    pub saved: Result<(), Failure>,
}

/// What the GUI knows about the session after a call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// Every vault that opened this run, sorted.
    pub vaults: Vec<String>,
    pub registered_vaults: Vec<String>,
    /// Where the session is.
    pub location: Location,
    /// What's at [`Self::location`]: the vaults themselves when no vault is open.
    pub listing: Result<Vec<Entry>, Failure>,
}

/// The answer to a call: the session afterwards, whether the call itself worked, and anything
/// nimbus-core had to say meanwhile (see `App::take_warnings`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub snapshot: Snapshot,
    pub failure: Option<Failure>,
    pub warnings: Vec<String>,
}

/// What [`Session::start`] loaded: the report to draw and, when a folder was named on the
/// command line and opened in `LOCAL`, that location. The layout restore uses it to move the
/// focused browser there instead of keeping the folder saved in the layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    pub report: Report,
    pub directory: Option<Location>,
}

impl State {
    /// The session's current location with its captured registration, when bound. A captured
    /// binding belongs only to the vault it was taken for: after the core position moved by
    /// name (for example to a focused tab whose folder couldn't be saved), the current vault
    /// is paired with no binding until [`report`] binds it afresh.
    fn current_location(&self) -> Location {
        match self.app.current_vault() {
            None => self.position.clone().unwrap_or_else(Location::home),
            Some(vault) => Location {
                binding: self
                    .position
                    .as_ref()
                    .filter(|location| location.vault.as_deref() == Some(vault.as_str()))
                    .and_then(|location| location.binding.clone()),
                vault: Some(vault),
                path: PathBuf::from(self.app.pwd()),
            },
        }
    }
}

impl Session {
    /// A session over `app`, not yet [started](Self::start).
    pub fn new(app: NimbusApp) -> Self {
        let handle = app.handle();
        Session {
            state: Arc::new(Mutex::new(State {
                app,
                started: false,
                position: None,
            })),
            app: Arc::new(RwLock::new(handle)),
            scratch: Arc::default(),
        }
    }

    /// The lock-free handle on the core session's opened vaults. Cloning is cheap; calls on it
    /// never wait for the session lock, so browsing is not held up by a transfer.
    pub(crate) fn app(&self) -> AppHandle {
        self.app.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Loads the user's session (`App::init`, off the async workers since it reads config files
    /// and opens every vault) and returns to the vault and directory it ended in last time. If
    /// it can't be loaded, the session stays empty and the report says why.
    ///
    /// When `directory` is given (the command line's folder), the LOCAL vault's matching
    /// folder is opened instead. If that path doesn't exist, isn't a folder or lies outside
    /// the LOCAL vault, the restored session stays where it was and the report carries a
    /// plain-language failure.
    pub async fn start(self, directory: Option<PathBuf>) -> Started {
        let init = tokio::task::spawn_blocking(NimbusApp::init).await;
        let mut state = self.state.lock().await;
        let mut failure = match init {
            Ok(Ok(app)) => {
                state.app = app;
                state.started = true;
                *self.app.write().unwrap_or_else(|e| e.into_inner()) = state.app.handle();
                state
                    .app
                    .restore_session()
                    .await
                    .err()
                    .map(|e| Failure::new("Couldn't return to where you left off.", &e))
            }
            Ok(Err(e)) => Some(Failure::new(
                "nimbus couldn't load your vaults, so none are available.",
                &e,
            )),
            Err(e) => Some(
                Failure::plain("nimbus couldn't load your vaults, so none are available.")
                    .with_detail(e.to_string()),
            ),
        };
        state.position = state.app.current_vault().and_then(|name| {
            let binding = state.app.bind(&name).ok()?;
            Some(Location {
                vault: Some(name),
                binding: Some(binding),
                path: PathBuf::from(state.app.pwd()),
            })
        });
        let mut opened = None;
        if state.started
            && let Some(directory) = directory
        {
            match open_local_directory(&mut state, &directory).await {
                Ok(location) => opened = Some(location),
                Err(directory_failure) => failure = Some(directory_failure),
            }
        }
        Started {
            report: report(&mut state, failure).await,
            directory: opened,
        }
    }

    /// Opens a local folder handed to the window after startup (a filesystem path in the
    /// `LOCAL` vault). On failure the session stays where it was and the report says why in
    /// plain words.
    pub async fn open_local_directory(self, directory: PathBuf) -> Report {
        let mut state = self.state.lock().await;
        let failure = open_local_directory(&mut state, &directory).await.err();
        report(&mut state, failure).await
    }

    /// Goes to `target`. If it can't be reached, the session goes back to where it was, so a
    /// folder that's gone doesn't drop the user somewhere else.
    pub async fn goto(self, target: Location) -> Report {
        let mut state = self.state.lock().await;
        let failure = match enter_location(&mut state, &target).await {
            Ok(()) => None,
            Err(EnterError::Stale(error)) => {
                // Never show a replacement vault's files under the old tab: return to My vaults
                // with the plain refusal in activity.
                let stale = Failure::stale("This folder couldn't be loaded", &error);
                return_home(&mut state).await;
                return report(&mut state, Some(stale)).await;
            }
            Err(EnterError::Other(e)) => Some(Failure::new(
                format!("Couldn't open {}.", describe(&target)),
                &e,
            )),
        };
        report(&mut state, failure).await
    }

    /// Lists the current location again, without moving.
    pub async fn refresh(self) -> Report {
        let mut state = self.state.lock().await;
        report(&mut state, None).await
    }

    /// What closing the window does before it exits: writes back the last edits made in other
    /// apps (an edit saved a moment before closing hasn't been picked up by the regular check
    /// yet), waits for the transfer queue to settle, then saves the session. All share one
    /// deadline, `wait` from now, so a vault that never answers or a queue that never finishes
    /// still lets closing give up after its deadline instead of waiting forever; a check that
    /// runs out of time comes back as [`Check::Failed`], so its edit is reported as not saved
    /// rather than lost.
    ///
    /// `settled` resolves once no queued job or plan being prepared is left. It is awaited
    /// after the edit checks so those still run while the queue is busy; if it runs out of
    /// time, closing reports the session as busy without trying to save. `focus` is the focused
    /// browser tab's location: the session is moved there before it's saved, within the same
    /// deadline. A failed move leaves the saved session intact so the next close can retry.
    pub async fn close_out(
        self,
        files: Vec<OpenedFile>,
        focus: Option<Location>,
        wait: Duration,
        settled: impl Future<Output = ()> + Send,
    ) -> Closed {
        let deadline = Instant::now() + wait;
        let mut checks = Vec::with_capacity(files.len());
        for file in files {
            let id = file.id;
            let (name, seen) = (file.item.name.clone(), file.seen);
            let check = match tokio::time::timeout_at(deadline, self.clone().check_edit(file)).await
            {
                Ok(check) => check,
                Err(_) => Check::Failed {
                    failure: Failure::plain(format!(
                        "Couldn't save your changes to “{name}” back to the vault: it's \
                         still busy."
                    )),
                    seen,
                },
            };
            checks.push((id, check));
        }
        let saved = match tokio::time::timeout_at(deadline, settled).await {
            Ok(()) => self.save_by(deadline, focus).await,
            Err(error) => Err(save_timeout(error)),
        };
        Closed { checks, saved }
    }

    /// Writes the session file, so the next start returns here. Does nothing for a session that
    /// never started.
    ///
    /// Gives up at `deadline` if a call still holds the session or a transfer, sync or other
    /// write is still in flight: a vault that never answers (a command origin waiting on a dead
    /// remote has no timeout) would otherwise keep the window from closing at all, and exiting
    /// mid-write would cancel the write partway. The write gate stays held until the save ends.
    async fn save_by(self, deadline: Instant, focus: Option<Location>) -> Result<(), Failure> {
        let app = self.app();
        let mut state = tokio::time::timeout_at(deadline, self.state.lock_owned())
            .await
            .map_err(save_timeout)?;
        let _write = tokio::time::timeout_at(deadline, app.lock_writes())
            .await
            .map_err(save_timeout)?;
        if !state.started {
            return Ok(());
        }
        if let Some(focus) = focus {
            restore_focus_by(&mut state, &focus, deadline).await?;
        }
        let saving = tokio::task::spawn_blocking(move || state.app.save());
        tokio::time::timeout_at(deadline, saving)
            .await
            .map_err(save_timeout)?
            .map_err(|e| {
                Failure::new("Couldn't remember where you were for next time.", &e.into())
            })?
            .map_err(|e| Failure::new("Couldn't remember where you were for next time.", &e))
    }
}

impl Session {
    /// Marks the directory to be retained if an edit is being recovered or a file may still
    /// be open. Pin the directory until every in-flight session call has released its handle,
    /// so an opener racing with close can't leave a later scratch directory unprotected.
    pub fn release_scratch(&self, keep: bool) {
        let Ok(mut scratch) = self.scratch.lock() else {
            return;
        };
        scratch.pinned |= keep;
        if !scratch.pinned {
            scratch.dir.take();
        }
    }
}

fn save_timeout(_: tokio::time::error::Elapsed) -> Failure {
    Failure::plain("Couldn't remember where you were for next time: a vault is still busy.")
}

/// Sends the session back to the list of vaults and forgets its captured position. Both a
/// stale navigation and a stale focused tab during close use this policy, so neither can
/// enter or save a folder in a replacement vault under the old name.
async fn return_home(state: &mut State) {
    let _ = state.app.cd(None).await;
    state.position = None;
}

/// Selecting a vault can succeed before entering its folder fails. Propagate either failure
/// so the caller leaves the saved position untouched and the window can offer a retry. On
/// success the session position follows the focused tab, so the next saved step or report
/// uses that vault's registration.
async fn restore_focus_by(
    state: &mut State,
    focus: &Location,
    deadline: Instant,
) -> Result<(), Failure> {
    // A focused tab captured an earlier registration that has since been replaced under the
    // same name. Saving it by name would enter and persist the replacement's folder (even at
    // the same path), so return to the vault list and let close succeed. A forgotten vault
    // has no current binding and keeps the existing failure path; an unbound restored tab and
    // a still-current binding are restored as before.
    let stale_binding = focus.binding.as_ref().is_some_and(|binding| {
        state
            .app
            .bind(binding.name())
            .is_ok_and(|current| &current != binding)
    });
    if stale_binding {
        return_home(state).await;
        return Ok(());
    }
    if location_of(&state.app).same_place(focus) {
        state.position = position_for(&state.app, focus);
        return Ok(());
    }
    tokio::time::timeout_at(deadline, navigate(&mut state.app, focus))
        .await
        .map_err(save_timeout)?
        .map_err(|e| {
            Failure::new(
                format!("Couldn't remember {} for next time.", describe(focus)),
                &e,
            )
        })?;
    state.position = position_for(&state.app, focus);
    Ok(())
}

/// The session position for `location`, with the registration currently bound under its name.
fn position_for(app: &NimbusApp, location: &Location) -> Option<Location> {
    let vault = location.vault.clone()?;
    Some(Location {
        vault: Some(vault.clone()),
        binding: app.bind(&vault).ok(),
        path: location.path.clone(),
    })
}

/// Moves `app` to `target`, from wherever it is (name-based, for restoring the saved position).
async fn navigate(app: &mut NimbusApp, target: &Location) -> anyhow::Result<()> {
    match &target.vault {
        None => app.cd(None).await,
        Some(vault) => navigate_bound(app, vault, &target.path).await,
    }
}

/// Moves `app` to `path` inside the named vault, selecting the vault by name first.
async fn navigate_bound(app: &mut NimbusApp, vault: &str, path: &Path) -> anyhow::Result<()> {
    app.select(vault.to_string())?;
    // Absolute, so it resolves from the vault's root whatever `select` left behind.
    app.cd(Some(path.to_string_lossy().into_owned())).await
}

enum EnterError {
    /// The target's captured registration no longer names the current vault under that name.
    Stale(anyhow::Error),
    Other(anyhow::Error),
}

/// Moves the session to `target`. A captured binding is kept and refused when stale; a
/// name-only target (a fresh navigation or restored layout) binds the current registration.
async fn enter_location(state: &mut State, target: &Location) -> Result<(), EnterError> {
    let Some(name) = target.vault.clone() else {
        state.app.cd(None).await.map_err(EnterError::Other)?;
        state.position = None;
        return Ok(());
    };
    let handle = state.app.handle();
    let binding = match target.binding.clone() {
        Some(binding) => {
            if state.app.bind(&name).ok().as_ref() != Some(&binding) {
                // Asking core to use the stale binding produces core's own refusal, which
                // carries the exact vault name and is recognised by `is_stale_registration`.
                let Err(error) = handle.list_at(&binding, &target.path).await else {
                    return Err(EnterError::Other(anyhow::anyhow!(
                        "“{name}” changed while it was being opened"
                    )));
                };
                return Err(EnterError::Stale(error));
            }
            binding
        }
        None => state.app.bind(&name).map_err(EnterError::Other)?,
    };
    let previous = state.current_location();
    if let Err(error) = navigate_bound(&mut state.app, &name, &target.path).await {
        restore_location(&mut state.app, &previous).await;
        return Err(EnterError::Other(error));
    }
    state.position = Some(Location {
        vault: Some(name),
        binding: Some(binding),
        path: target.path.clone(),
    });
    Ok(())
}

/// Best effort: the place we just were was reachable a moment ago.
async fn restore_location(app: &mut NimbusApp, previous: &Location) {
    match &previous.vault {
        None => {
            let _ = app.cd(None).await;
        }
        Some(vault) => {
            if app.select(vault.clone()).is_ok() {
                let _ = app
                    .cd(Some(previous.path.to_string_lossy().into_owned()))
                    .await;
            }
        }
    }
}

/// Opens a filesystem folder in `LOCAL`, returning the bound location reached. Core maps the
/// path and checks that it is a folder inside the local vault; a failure leaves the session at
/// the position it had before (the restored one at startup) so a bad command-line path never
/// drops the user somewhere else.
async fn open_local_directory(state: &mut State, directory: &Path) -> Result<Location, Failure> {
    let could_not =
        |e: anyhow::Error| Failure::new(format!("Couldn't open “{}”.", directory.display()), &e);
    let path = state
        .app
        .local_vault_directory(directory)
        .map_err(could_not)?;
    let name = NimbusApp::local_vault_name().to_owned();
    let binding = state.app.bind(&name).map_err(could_not)?;
    let target = Location {
        vault: Some(name.clone()),
        binding: Some(binding.clone()),
        path: path.clone(),
    };
    let previous = state.current_location();
    if let Err(error) = navigate_bound(&mut state.app, &name, &path).await {
        restore_location(&mut state.app, &previous).await;
        return Err(could_not(error));
    }
    state.position = Some(target.clone());
    Ok(target)
}

/// Where `app` is now.
fn location_of(app: &NimbusApp) -> Location {
    match app.current_vault() {
        None => Location::home(),
        Some(vault) => Location {
            vault: Some(vault),
            binding: None,
            path: PathBuf::from(app.pwd()),
        },
    }
}

/// How a location is named in a message: a folder by its name and vault, a vault root by the
/// vault's name.
fn describe(location: &Location) -> String {
    match (&location.vault, location.path.file_name()) {
        (None, _) => String::from("the list of vaults"),
        (Some(vault), None) => format!("the vault “{vault}”"),
        (Some(vault), Some(name)) => {
            format!("the folder “{}” in “{vault}”", name.to_string_lossy())
        }
    }
}

/// The [`Report`] for the session's current state, with `failure` as the call's outcome.
async fn report(state: &mut State, failure: Option<Failure>) -> Report {
    let handle = state.app.handle();
    let mut location = state.current_location();
    let mut failure = failure;
    let listing = match &location.vault {
        None => Ok(handle.vault_names().into_iter().map(Entry::vault).collect()),
        Some(vault_name) => {
            let binding = match location.binding.clone() {
                Some(binding) => Some(binding),
                None => match state.app.bind(vault_name) {
                    Ok(binding) => {
                        location.binding = Some(binding.clone());
                        state.position = Some(location.clone());
                        Some(binding)
                    }
                    Err(e) => {
                        failure = Some(Failure::operation("This folder couldn't be loaded.", &e));
                        None
                    }
                },
            };
            match binding {
                None => Err(failure
                    .clone()
                    .unwrap_or_else(|| Failure::plain("This folder couldn't be loaded."))),
                Some(binding) => match list_location(&handle, &binding, &location.path).await {
                    Ok(entries) => Ok(entries),
                    Err(error) if error.stale => {
                        return_home(state).await;
                        location = Location::home();
                        failure = Some(error);
                        Ok(handle.vault_names().into_iter().map(Entry::vault).collect())
                    }
                    Err(error) => Err(error),
                },
            }
        }
    };
    Report {
        snapshot: Snapshot {
            vaults: state.app.vault_names(),
            registered_vaults: state.app.registered_vault_names(),
            location,
            listing,
        },
        failure,
        warnings: state.app.take_warnings(),
    }
}

async fn list_location(
    handle: &AppHandle,
    binding: &VaultRef,
    path: &Path,
) -> Result<Vec<Entry>, Failure> {
    handle
        .list_at(binding, path)
        .await
        .map(|objects| objects.iter().filter_map(Entry::from_object).collect())
        .map_err(|e| {
            if nimbus_core::app::is_stale_registration(&e) {
                Failure::stale("This folder couldn't be loaded", &e)
            } else {
                Failure::new("This folder couldn't be loaded.", &e)
            }
        })
}

/// The binding captured on a planned item. A step or opened file must never fall back to the
/// current registration of its vault name: an unbound item is refused with the same plain
/// message as the other checks, and a replaced registration is refused by nimbus-core.
pub(super) fn item_binding(item: &Item) -> anyhow::Result<&VaultRef> {
    item.binding
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("Open the folder again first."))
}

#[cfg(test)]
#[path = "../tests/session.rs"]
mod tests;
