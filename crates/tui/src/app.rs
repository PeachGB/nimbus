use crate::command;
use crate::event::{AppEvent, Event, EventHandler};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use nimbus_core::app::{App as NimbusApp, SaveOutcome, VaultRef};
use nimbus_core::queue::{
    ConfirmedKind, JobEvent, JobEvents, JobId, JobOperation, JobOutcome, JobQueue, JobSnapshot,
};
use nimbus_creator::{App as CreatorApp, Outcome as CreatorOutcome};
use nimbus_vault::object::{Object, ObjectId};
use ratatui::{DefaultTerminal, widgets::ListState};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

#[derive(Default, Debug, PartialEq, Eq)]
pub enum AppMode {
    #[default]
    Root,
    Vault(String),
    New,
    Quit,
}

/// Application.
pub struct App {
    /// Current screen.
    pub mode: AppMode,
    /// Event handler.
    pub events: EventHandler,
    pub nimbus: NimbusApp,
    /// Vault names shown on the root screen.
    pub vaults: Vec<String>,
    pub vault_state: ListState,
    /// Every object in the current working directory, as the vault reported them.
    pub objects: Vec<Object>,
    /// Indices into [`Self::objects`], in display order — what the list actually shows once the
    /// filter, hidden-file setting and sort have been applied. `object_state` indexes *this*,
    /// not `objects`, so a filtered list still selects the right thing.
    pub visible: Vec<usize>,
    pub object_state: ListState,
    /// Last error/info message, shown in the status bar.
    pub status: Option<String>,
    /// `Some(buffer)` while the `:`-command line is open and being typed into.
    pub command: Option<String>,
    /// `Some(wizard)` while the vault creator wizard is up, taking over rendering and key
    /// input. Driven from this app's own event loop (not `nimbus_creator::run`'s blocking,
    /// self-threaded entry point) so the two don't compete for terminal input.
    pub creator: Option<CreatorApp>,
    /// The object waiting to be pasted, yanked with `y` (copy) or `d` (cut).
    pub clipboard: Option<Clipboard>,
    /// `Some(scroll_offset)` while the help overlay is up.
    pub help: Option<u16>,
    /// `Some(pending)` while a destructive action waits on a y/n answer in the status bar.
    pub confirm: Option<Confirm>,
    /// Names marked with space, which bulk operations act on instead of the cursor.
    ///
    /// Names, not indices: a refresh renumbers the list but doesn't rename its contents, so
    /// indices would silently come to mean different objects after any mutation.
    pub marked: HashSet<String>,
    /// Private (0700) directory holding the temp copies of opened objects; made on first use
    /// and deleted with the app. Copies handed to a GUI opener live until then, since it may
    /// still be reading them.
    pub scratch: Option<tempfile::TempDir>,
    /// `Some(text)` while a `/` filter is narrowing the listing.
    pub filter: Option<String>,
    /// Whether keystrokes are currently going into [`Self::filter`] rather than acting as
    /// bindings; the filter itself stays applied after the user stops typing.
    pub filtering: bool,
    /// `Some(prompt)` while `c` is asking for a new name for the selected object.
    pub rename: Option<RenamePrompt>,
    pub sort: SortKey,
    pub sort_reverse: bool,
    /// Whether dot-prefixed names are listed.
    pub show_hidden: bool,
    /// Background queue for long vault operations, and the channel its events arrive on.
    pub jobs: JobQueue,
    pub job_events: JobEvents,
    /// Cut paste batches waiting to finish: the job clears the clipboard only if every move in
    /// its batch succeeded and the clipboard still holds those entries.
    paste_jobs: HashMap<JobId, PendingPaste>,
}

/// What a keypress on a file should do with the temp copy it fetches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenWith {
    /// The OS's file-association handler, falling back to a text editor when there's none
    /// (enter/`l`/`→`) — the guess that's right for most files.
    Handler,
    /// A text editor, skipping the association entirely (`e`). The way to read or edit something
    /// the OS would rather hand to a GUI app, or has no answer for at all.
    Editor,
    /// The file itself, as a program (`r`).
    Run,
}

/// How the launched program left things, which decides what the status bar can honestly claim.
enum Launch {
    /// We waited for it and it exited, so the temp copy is final and can be written back. Any
    /// note is what the exit itself is worth mentioning (a non-zero status, a fatal signal) — the
    /// edits on disk are just as real either way, so it never stands in the way of saving them.
    Waited(Option<String>),
    /// The OS opener returned immediately, having handed off to something that may still be
    /// running — anything written after this point is out of our reach.
    HandedOff,
    /// A program ran to completion. Carries its own status message; there's nothing to write back.
    Ran(String),
    /// Nothing was launched. Carries the reason.
    Failed(String),
}

/// Opens `path` in `$EDITOR` (or the platform default) and waits for it to exit.
///
/// How it exited is a note, not a failure. Editors exit non-zero for reasons that have nothing to
/// do with whether the file was written — vim's `:cq`, a shell wrapper passing something else's
/// status through, a signal from being suspended and killed — and the only thing that decides
/// what goes back to the vault is what's on disk. The one real failure is not starting at all.
fn launch_editor(path: &std::path::Path) -> Launch {
    match nimbus_core::opener::editor_command().arg(path).status() {
        Ok(status) if status.success() => Launch::Waited(None),
        Ok(status) => Launch::Waited(Some(format!("editor exited with {status}"))),
        Err(e) => Launch::Failed(format!("couldn't start the editor: {e}")),
    }
}

/// An in-progress rename: the object being renamed, and the name being typed for it.
pub struct RenamePrompt {
    /// The object's current name, needed to address it when the rename is submitted — the
    /// cursor may not still be on it by then, and `input` has already been edited away from it.
    pub original: String,
    /// The new name, pre-filled with `original` so a small edit (an extension, a suffix) doesn't
    /// mean retyping the whole thing.
    pub input: String,
}

/// An action held back until the user confirms it, so a single keypress can't destroy anything.
pub struct Confirm {
    /// The question to put in the status bar.
    pub prompt: String,
    /// What to run on `y`; dropped on anything else.
    pub action: ConfirmAction,
}

/// What a confirmation will do once accepted.
pub enum ConfirmAction {
    /// Session-level events run in order on `y`.
    Events(Vec<AppEvent>),
    /// One background job's operations, submitted atomically so a full queue rejects the whole
    /// confirmation before anything runs.
    Batch(Vec<JobOperation>),
}

/// What the object list is ordered by. Directories always come first regardless — a file
/// manager that interleaves them is much harder to scan.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum SortKey {
    #[default]
    Name,
    Size,
    Modified,
}

impl SortKey {
    /// Cycles to the next key, for the `s` binding.
    pub fn next(self) -> Self {
        match self {
            SortKey::Name => SortKey::Size,
            SortKey::Size => SortKey::Modified,
            SortKey::Modified => SortKey::Name,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SortKey::Name => "name",
            SortKey::Size => "size",
            SortKey::Modified => "modified",
        }
    }
}

/// What `y`/`d` picked up, to be copied or moved on the next `p`.
pub struct Clipboard {
    pub entries: Vec<ClipboardEntry>,
    /// Whether to `mv` (cut) rather than `cp` (copy) on paste.
    pub cut: bool,
}

impl Clipboard {
    /// How the clipboard reads in the status bar.
    pub fn label(&self) -> String {
        match self.entries.as_slice() {
            [one] => one.name.clone(),
            many => format!("{} objects", many.len()),
        }
    }
}

/// One object on the clipboard: its source is pinned to the vault registration it was yanked
/// from, together with an absolute path inside that vault. Resolving the bare vault name again at
/// paste time could act on a replacement registered under the same name after a forget.
pub struct ClipboardEntry {
    /// The vault registration captured when the object was yanked. Pastes plan through
    /// `plan_cp_from`/`plan_mv_from`, which refuse it as stale if that vault has since been
    /// forgotten or replaced under the same name.
    pub vault: VaultRef,
    /// Absolute path of the object inside `vault`, so a paste still finds it after navigating
    /// away — including into a different vault.
    pub path: PathBuf,
    /// The object's own name, for display in the status bar.
    pub name: String,
}

/// A submitted cut paste: clearing the clipboard waits for the whole batch to succeed.
struct PendingPaste {
    /// Each entry's `(vault, path)` pair, compared with the live clipboard at completion so a new
    /// yank made while the paste runs is not cleared by the older job.
    sources: Vec<(VaultRef, PathBuf)>,
    cut: bool,
}

impl App {
    fn with_runtime(nimbus: NimbusApp, status: Option<String>, events: EventHandler) -> Self {
        let vaults = nimbus.vault_names();
        let (jobs, job_events) = JobQueue::new(nimbus.handle());
        let mut vault_state = ListState::default();
        if !vaults.is_empty() {
            vault_state.select(Some(0));
        }
        Self {
            mode: AppMode::default(),
            events,
            nimbus,
            vaults,
            vault_state,
            objects: Vec::new(),
            visible: Vec::new(),
            object_state: ListState::default(),
            status,
            command: None,
            creator: None,
            clipboard: None,
            help: None,
            confirm: None,
            marked: HashSet::new(),
            scratch: None,
            filter: None,
            filtering: false,
            rename: None,
            sort: SortKey::default(),
            sort_reverse: false,
            show_hidden: false,
            jobs,
            job_events,
            paste_jobs: HashMap::new(),
        }
    }

    pub fn running(&self) -> bool {
        self.mode != AppMode::Quit
    }
}

#[cfg(test)]
impl App {
    /// Builds an `App` around an already-made core session without starting an input thread,
    /// so headless tests can drive enqueue, cancel and completion flows.
    pub(crate) fn test_with_nimbus(nimbus: NimbusApp) -> Self {
        Self::with_runtime(nimbus, None, EventHandler::test_new())
    }
}

/// `message` (if any) and then each of `warnings`, as one status-bar text (it wraps), or
/// `None` when there is nothing to say.
fn with_warnings(message: Option<String>, warnings: Vec<String>) -> Option<String> {
    let parts: Vec<String> = message.into_iter().chain(warnings).collect();
    (!parts.is_empty()).then(|| parts.join("  ·  "))
}

/// The status-bar text for a creator wizard that kept a key file without saving a config, or
/// `None` when it didn't.
fn unsaved_key_status(outcome: &CreatorOutcome) -> Option<String> {
    let notices = outcome
        .unsaved_key_file
        .as_deref()
        .map(nimbus_creator::kept_key_notice);
    with_warnings(None, notices.into_iter().collect())
}

impl Default for App {
    fn default() -> Self {
        // Nothing can be printed here: the terminal already belongs to the TUI, which would
        // paint over it. What init has to say goes in the status bar instead.
        let (mut nimbus, startup_error) = match NimbusApp::init() {
            Ok(a) => (a, None),
            Err(e) => (NimbusApp::default(), Some(format!("ERROR: {e}"))),
        };
        let status = with_warnings(startup_error, nimbus.take_warnings());
        Self::with_runtime(nimbus, status, EventHandler::new())
    }
}

impl App {
    /// Constructs a new instance of [`App`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Run the application's main loop.
    pub async fn run(mut self, mut terminal: DefaultTerminal) -> color_eyre::Result<()> {
        let result = self.run_loop(&mut terminal).await;
        self.finish_run(result).await
    }

    async fn run_loop(&mut self, terminal: &mut DefaultTerminal) -> color_eyre::Result<()> {
        while self.running() {
            terminal.draw(|frame| {
                if let Some(creator) = &self.creator {
                    nimbus_creator::ui::render(creator, frame);
                } else {
                    frame.render_widget(&mut *self, frame.area());
                }
            })?;
            self.handle_events(terminal).await?;
        }
        Ok(())
    }

    /// Cancels and waits for background jobs on every exit path, including a terminal draw or
    /// event error, before propagating that error.
    async fn finish_run(&mut self, result: color_eyre::Result<()>) -> color_eyre::Result<()> {
        self.shutdown_jobs().await;
        result
    }

    /// Cancels queued jobs and the running one and waits for its cleanup before the runtime
    /// stops, so quitting with `q`/Ctrl-C can't abort a write part-way. Events are drained only
    /// to unblock delivery: no listing refresh, status or clipboard handling runs while leaving,
    /// so an unreachable origin can't delay exit after cleanup. Old blocking operations made
    /// quitting wait for the operation too; cancelling first usually makes it quicker.
    async fn shutdown_jobs(&mut self) {
        let queue = self.jobs.clone();
        let mut cancelling = Box::pin(queue.cancel_waiting());
        loop {
            tokio::select! {
                _ = &mut cancelling => break,
                Some(_event) = self.job_events.recv() => {}
            }
        }
        while let Some(id) = self.jobs.running().map(|job| job.id) {
            self.jobs.cancel(id).await;
            while self.jobs.running().is_some() {
                match self.job_events.recv().await {
                    Some(_event) => {}
                    None => return,
                }
            }
        }
    }

    pub async fn handle_events(
        &mut self,
        terminal: &mut DefaultTerminal,
    ) -> color_eyre::Result<()> {
        enum Ready {
            Terminal(color_eyre::Result<Event>),
            Job(Option<JobEvent>),
        }
        // Wait on the terminal events and background-job events together. Both are async
        // channels, so waiting yields the runtime instead of blocking a worker thread that a
        // running transfer task might need.
        let ready = {
            let events = &mut self.events;
            let job_events = &mut self.job_events;
            tokio::select! {
                event = events.next() => Ready::Terminal(event),
                job = job_events.recv() => Ready::Job(job),
            }
        };
        match ready {
            Ready::Terminal(event) => self.handle_terminal_event(event?, terminal).await?,
            Ready::Job(Some(event)) => self.handle_job_event(event).await,
            Ready::Job(None) => {}
        }
        Ok(())
    }

    async fn handle_terminal_event(
        &mut self,
        event: Event,
        terminal: &mut DefaultTerminal,
    ) -> color_eyre::Result<()> {
        match event {
            Event::Tick => self.tick(),
            Event::Crossterm(event) => match event {
                crossterm::event::Event::Key(key_event)
                    if key_event.kind == crossterm::event::KeyEventKind::Press =>
                {
                    self.handle_key_event(key_event, terminal).await?
                }
                _ => {}
            },
            Event::App(app_event) => self.apply_app_event(app_event).await,
            // Being stopped (ctrl-z) doesn't ask first, so the shell that took over left raw mode
            // and the alt screen behind. Claim the terminal again and repaint over whatever it
            // wrote there; the next loop iteration draws.
            Event::Resumed => {
                *terminal = ratatui::init();
                terminal.clear()?;
            }
        }
        Ok(())
    }

    /// Handles the key events and updates the state of [`App`].
    pub async fn handle_key_event(
        &mut self,
        key_event: KeyEvent,
        terminal: &mut DefaultTerminal,
    ) -> color_eyre::Result<()> {
        if let Some(creator) = self.creator.as_mut() {
            creator.handle_key_event(key_event)?;
            if !creator.is_running()
                && let Some(creator) = self.creator.take()
            {
                self.finish_creator_wizard(creator.into_result());
            }
            return Ok(());
        }

        if self.command.is_some() {
            self.handle_key_command(key_event).await;
            return Ok(());
        }

        if key_event.code == KeyCode::Char('c') && key_event.modifiers == KeyModifiers::CONTROL {
            self.events.send(AppEvent::Quit);
            return Ok(());
        }

        if self.filtering {
            self.handle_key_filter(key_event);
            return Ok(());
        }

        if self.rename.is_some() {
            self.handle_key_rename(key_event).await;
            return Ok(());
        }

        // Ahead of every other binding: while a confirmation is up, no key may mean what it
        // usually means, or a stray `d`/`p` would act on the list behind the question.
        if self.confirm.is_some() {
            self.handle_key_confirm(key_event).await;
            return Ok(());
        }

        if self.help.is_some() {
            self.handle_key_help(key_event);
            return Ok(());
        }

        match key_event.code {
            KeyCode::Char(':') => {
                self.command = Some(String::new());
                return Ok(());
            }
            KeyCode::Char('?') => {
                self.help = Some(0);
                return Ok(());
            }
            KeyCode::Char('n') => {
                self.apply_app_event(AppEvent::New { path: None }).await;
                return Ok(());
            }
            _ => {}
        }

        match &self.mode {
            AppMode::Root => self.handle_key_root(key_event).await,
            AppMode::Vault(_) => self.handle_key_vault(key_event, terminal).await,
            AppMode::New | AppMode::Quit => Ok(()),
        }
    }

    async fn handle_key_root(&mut self, key_event: KeyEvent) -> color_eyre::Result<()> {
        match key_event.code {
            // Esc cancels a background job first; with nothing running it quits as before.
            KeyCode::Esc => {
                if !self.cancel_running_job().await {
                    self.events.send(AppEvent::Quit);
                }
            }
            KeyCode::Char('q') => self.events.send(AppEvent::Quit),
            KeyCode::Up | KeyCode::Char('k') => self.select_previous(Selector::Vault),
            KeyCode::Down | KeyCode::Char('j') => self.select_next(Selector::Vault),
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                if let Some(i) = self.vault_state.selected()
                    && let Some(name) = self.vaults.get(i).cloned()
                {
                    self.enter_vault(name).await;
                }
            }
            KeyCode::Char('x') | KeyCode::Delete => self.confirm_forget_vault(),
            KeyCode::Char('R') => {
                self.refresh_vaults();
                self.status = Some("refreshed".to_string());
            }
            _ => {}
        }
        Ok(())
    }

    async fn handle_key_vault(
        &mut self,
        key_event: KeyEvent,
        terminal: &mut DefaultTerminal,
    ) -> color_eyre::Result<()> {
        match key_event.code {
            KeyCode::Char('q') => self.events.send(AppEvent::Quit),
            KeyCode::Up | KeyCode::Char('k') => self.select_previous(Selector::Object),
            KeyCode::Down | KeyCode::Char('j') => self.select_next(Selector::Object),
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                if let Some(object) = self.selected_object().cloned() {
                    match object {
                        Object::Branch { name, .. } => self.descend(name).await,
                        Object::Leaf { name, id, .. } => {
                            self.open_object(name, id, terminal, OpenWith::Handler)
                                .await;
                        }
                        Object::Root { .. } => {}
                    }
                }
            }
            // `e` and `r` are the two ways to say what enter only guesses at: a file the OS would
            // hand to something else (or nothing at all) still opens in `$EDITOR` on demand, and
            // a program is run rather than looked at.
            KeyCode::Char('e') => self.open_selected(terminal, OpenWith::Editor).await,
            KeyCode::Char('r') => self.open_selected(terminal, OpenWith::Run).await,
            // Esc does double duty: an active filter is the more recent, more surprising state
            // to be in, so clear that first; then cancel a running background job if there is
            // one; and only with neither in the way navigate up. `h`/Left always navigate.
            KeyCode::Esc => self.escape_vault().await,
            KeyCode::Left | KeyCode::Char('h') => {
                self.ascend().await;
            }
            KeyCode::Char('y') => self.yank(false),
            KeyCode::Char('d') => self.yank(true),
            KeyCode::Char('p') => self.paste().await,
            // `a`/`t` open the command line pre-filled rather than adding a prompt of their own:
            // a new object's name has to be typed from scratch either way, so there'd be nothing
            // for a dedicated prompt to offer. `c` is different — see `begin_rename`.
            KeyCode::Char('c') | KeyCode::F(2) => self.begin_rename(),
            KeyCode::Char('a') => self.command = Some("mkdir ".to_string()),
            KeyCode::Char('t') => self.command = Some("touch ".to_string()),
            KeyCode::Char('x') | KeyCode::Delete => self.confirm_delete(),
            KeyCode::Char(' ') => self.toggle_mark(),
            KeyCode::Char('/') => {
                self.filtering = true;
                self.filter = Some(String::new());
                self.apply_view();
            }
            KeyCode::Char('s') => {
                self.sort = self.sort.next();
                self.apply_view();
                self.status = Some(self.sort_description());
            }
            KeyCode::Char('S') => {
                self.sort_reverse = !self.sort_reverse;
                self.apply_view();
                self.status = Some(self.sort_description());
            }
            KeyCode::Char('.') => {
                self.show_hidden = !self.show_hidden;
                self.apply_view();
                self.status = Some(if self.show_hidden {
                    "showing hidden objects".to_string()
                } else {
                    "hiding hidden objects".to_string()
                });
            }
            KeyCode::Char('R') => {
                self.refresh_objects().await;
                self.status = Some("refreshed".to_string());
            }
            _ => {}
        }
        Ok(())
    }

    fn selected_object_name(&self) -> Option<String> {
        self.selected_object().map(Object::get_name)
    }

    fn sort_description(&self) -> String {
        format!(
            "sort: {} {}",
            self.sort.label(),
            if self.sort_reverse { "desc" } else { "asc" }
        )
    }

    /// Types into the `/` filter. The listing narrows on every keystroke, so the result is
    /// visible before committing; Enter just stops typing and leaves the filter applied.
    fn handle_key_filter(&mut self, key_event: KeyEvent) {
        match key_event.code {
            KeyCode::Esc => self.clear_filter(),
            KeyCode::Enter => {
                self.filtering = false;
                // An empty filter isn't a filter — leaving it set would show a pointless
                // `filter:` indicator that Esc then has to be spent clearing.
                if self.filter.as_ref().is_some_and(String::is_empty) {
                    self.filter = None;
                }
            }
            KeyCode::Backspace => {
                if let Some(filter) = self.filter.as_mut() {
                    filter.pop();
                }
                self.apply_view();
            }
            KeyCode::Char(c) => {
                if let Some(filter) = self.filter.as_mut() {
                    filter.push(c);
                }
                self.apply_view();
            }
            _ => {}
        }
    }

    /// Opens the rename prompt for the selected object, pre-filled with its current name.
    ///
    /// Unlike `a`/`t`, this gets a prompt of its own rather than pre-filling the `:` line: a
    /// rename is usually a small edit to a name that already exists, so starting from that name
    /// with it ready to edit is the whole convenience — typing `rename notes.txt ` and then the
    /// full new name spells out far more than the change is worth.
    fn begin_rename(&mut self) {
        let Some(original) = self.selected_object_name() else {
            self.status = Some("nothing selected".to_string());
            return;
        };
        self.rename = Some(RenamePrompt {
            input: original.clone(),
            original,
        });
    }

    /// Types into the rename prompt. Enter submits, Esc abandons it.
    async fn handle_key_rename(&mut self, key_event: KeyEvent) {
        match key_event.code {
            KeyCode::Esc => {
                self.rename = None;
                self.status = None;
            }
            KeyCode::Enter => {
                let Some(prompt) = self.rename.take() else {
                    return;
                };
                let new_name = prompt.input.trim().to_string();
                // Submitting the name it already had isn't an error, it's a no-op — but core
                // would reject it as "already exists", which reads like a failure.
                if new_name.is_empty() || new_name == prompt.original {
                    self.status = None;
                    return;
                }
                let Some(vault) = self.nimbus.current_vault() else {
                    return;
                };
                // Fully qualified for the same reason a yank is: a name containing a colon
                // must not be read as a vault prefix.
                let path = format!(
                    "{}:{}",
                    vault,
                    PathBuf::from(self.nimbus.pwd())
                        .join(&prompt.original)
                        .display()
                );
                self.apply_app_event(AppEvent::Rename {
                    path,
                    new_name,
                    vault: None,
                })
                .await;
            }
            KeyCode::Backspace => {
                if let Some(prompt) = self.rename.as_mut() {
                    prompt.input.pop();
                }
            }
            KeyCode::Char(c) => {
                if let Some(prompt) = self.rename.as_mut() {
                    prompt.input.push(c);
                }
            }
            _ => {}
        }
    }

    fn clear_filter(&mut self) {
        self.filter = None;
        self.filtering = false;
        self.apply_view();
    }

    /// Arms a delete of the selected object, to run only once the user answers `y`.
    ///
    /// The object is addressed as a fully-qualified `vault:/path` for the same reason a yank is:
    /// it's what keeps a name containing a colon from being read as a vault prefix.
    fn confirm_delete(&mut self) {
        let Some(vault) = self.nimbus.current_vault() else {
            return;
        };
        let targets = self.targets();
        if targets.is_empty() {
            self.status = Some("nothing selected".to_string());
            return;
        }

        let prompt = match targets.as_slice() {
            [one] => match one {
                Object::Branch { name, .. } => {
                    format!("delete {name}/ and everything in it? (y/N)")
                }
                other => format!("delete {}? (y/N)", other.get_name()),
            },
            many => {
                let directories = many
                    .iter()
                    .filter(|o| matches!(o, Object::Branch { .. }))
                    .count();
                let scope = if directories > 0 {
                    format!(
                        " ({directories} director{} — contents included)",
                        if directories == 1 { "y" } else { "ies" }
                    )
                } else {
                    String::new()
                };
                format!("delete {} objects{scope}? (y/N)", many.len())
            }
        };

        let mut operations = Vec::with_capacity(targets.len());
        for object in &targets {
            // Fully qualified for the same reason a yank is: it's what stops a name containing
            // a colon from being read as a vault prefix. The confirmed kind lets a folder take
            // its contents with it (the prompt already says so) while refusing if a file the
            // user agreed to delete was replaced by a folder, or the other way around.
            let path = format!(
                "{}:{}",
                vault,
                PathBuf::from(self.nimbus.pwd())
                    .join(object.get_name())
                    .display()
            );
            match self
                .nimbus
                .plan_confirmed_delete(path, None, ConfirmedKind::of(object))
            {
                Ok(operation) => operations.push(operation),
                Err(error) => {
                    self.status = Some(error.to_string());
                    return;
                }
            }
        }

        self.confirm = Some(Confirm {
            prompt,
            action: ConfirmAction::Batch(operations),
        });
    }

    /// Arms an unregister of the selected vault. Worth confirming even though no data is
    /// destroyed — re-registering means finding the config file again.
    fn confirm_forget_vault(&mut self) {
        let Some(name) = self
            .vault_state
            .selected()
            .and_then(|i| self.vaults.get(i))
            .cloned()
        else {
            return;
        };
        self.confirm = Some(Confirm {
            prompt: format!("stop tracking vault {name}? its files are left alone (y/N)"),
            action: ConfirmAction::Events(vec![AppEvent::Forget { vault: name }]),
        });
    }

    /// Answers a pending [`Confirm`]: `y` runs it, anything else drops it. Deliberately not
    /// keyed to Enter — the whole point is that the confirming key isn't one the user is
    /// already leaning on.
    async fn handle_key_confirm(&mut self, key_event: KeyEvent) {
        let Some(confirm) = self.confirm.take() else {
            return;
        };
        match key_event.code {
            KeyCode::Char('y' | 'Y') => match confirm.action {
                ConfirmAction::Events(events) => {
                    for event in events {
                        self.apply_app_event(event).await;
                    }
                }
                ConfirmAction::Batch(operations) => {
                    self.enqueue_operations(operations, None);
                }
            },
            _ => self.status = Some("cancelled".to_string()),
        }
    }

    fn handle_key_help(&mut self, key_event: KeyEvent) {
        match key_event.code {
            KeyCode::Esc | KeyCode::Char('q' | '?') => self.help = None,
            KeyCode::Down | KeyCode::Char('j') => {
                self.help = self.help.map(|offset| offset.saturating_add(1));
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.help = self.help.map(|offset| offset.saturating_sub(1));
            }
            _ => {}
        }
    }

    /// Picks up the selected object for a later `p`. Each entry records the vault's current
    /// registration binding and the object's absolute path, so the paste still resolves after
    /// navigating elsewhere — including into a different vault, which is what makes cross-vault
    /// copy/move work from the keyboard. Capturing the binding now also ties the entry to this
    /// vault: forgetting and re-registering the name later makes the paste refuse it as stale
    /// instead of moving or copying the replacement's object. If binding fails, the error is
    /// shown and the existing clipboard is left alone.
    fn yank(&mut self, cut: bool) {
        let Some(vault) = self.nimbus.current_vault() else {
            return;
        };
        let targets = self.targets();
        if targets.is_empty() {
            return;
        }
        let vault = match self.nimbus.bind(&vault) {
            Ok(vault) => vault,
            Err(error) => {
                self.status = Some(error.to_string());
                return;
            }
        };
        let directory = PathBuf::from(self.nimbus.pwd());

        let entries: Vec<ClipboardEntry> = targets
            .iter()
            .map(|object| {
                let name = object.get_name();
                let path = directory.join(&name);
                ClipboardEntry {
                    vault: vault.clone(),
                    path,
                    name,
                }
            })
            .collect();

        let clipboard = Clipboard { entries, cut };
        self.status = Some(format!(
            "{} {} — press p to paste",
            if cut { "cut" } else { "yanked" },
            clipboard.label()
        ));
        self.clipboard = Some(clipboard);
        // The marks have done their job; leaving them set makes the next `x` or `y` act on a
        // selection the user has mentally moved on from.
        self.marked.clear();
    }

    /// Copies (or moves, for a cut) the clipboard's objects into the directory currently being
    /// browsed. Each entry's already-bound source vault and absolute path go through
    /// `plan_cp_from`/`plan_mv_from`, while only the destination is resolved against the session
    /// now. That keeps the source tied to the vault registration it was yanked from: if that
    /// vault was forgotten or replaced under the same name, the first stale entry refuses the
    /// whole paste with the plain error in the status bar and nothing is queued or changed. Every
    /// entry is queued as one job, stopping at the first failure; the cut clipboard clears only
    /// once the whole batch has succeeded.
    async fn paste(&mut self) {
        let Some(clipboard) = &self.clipboard else {
            self.status = Some("nothing to paste".to_string());
            return;
        };
        let Some(vault) = self.nimbus.current_vault() else {
            self.status = Some("no vault selected".to_string());
            return;
        };

        let cut = clipboard.cut;
        let sources: Vec<(VaultRef, PathBuf)> = clipboard
            .entries
            .iter()
            .map(|entry| (entry.vault.clone(), entry.path.clone()))
            .collect();
        let destination = format!("{}:{}", vault, self.nimbus.pwd());

        let mut operations = Vec::with_capacity(sources.len());
        for (source_vault, source_path) in &sources {
            let planned = if cut {
                self.nimbus.plan_mv_from(
                    source_vault.clone(),
                    source_path.clone(),
                    destination.clone(),
                    false,
                )
            } else {
                self.nimbus.plan_cp_from(
                    source_vault.clone(),
                    source_path.clone(),
                    destination.clone(),
                    false,
                )
            };
            match planned {
                Ok(operation) => operations.push(operation),
                Err(error) => {
                    self.status = Some(error.to_string());
                    return;
                }
            }
        }
        let pending = cut.then_some(PendingPaste { sources, cut });
        self.enqueue_operations(operations, pending);
    }

    async fn handle_key_command(&mut self, key_event: KeyEvent) {
        match key_event.code {
            KeyCode::Esc => {
                self.command = None;
                self.status = None;
            }
            KeyCode::Enter => {
                let line = self.command.take().unwrap_or_default();
                if line.trim().is_empty() {
                    return;
                }
                // Intercepted before clap, which would otherwise render its own multi-line help
                // as a parse *error* — unreadable in the single-line status bar.
                if line.trim() == "help" {
                    self.help = Some(0);
                    self.status = None;
                    return;
                }
                match command::parse(&line) {
                    Ok(event) => self.apply_app_event(event).await,
                    Err(msg) => self.status = Some(msg),
                }
            }
            KeyCode::Backspace => {
                if let Some(buffer) = self.command.as_mut() {
                    buffer.pop();
                }
            }
            KeyCode::Char(c) => {
                if let Some(buffer) = self.command.as_mut() {
                    buffer.push(c);
                }
            }
            _ => {}
        }
    }

    /// Executes a fully-parsed [`AppEvent`] against `nimbus`, whether it came from a keybinding
    /// (e.g. `q` sending `Quit`) or from the `:`-command line. Mirrors `nimbus-cli`'s `dispatch`.
    async fn apply_app_event(&mut self, event: AppEvent) {
        match event {
            AppEvent::Quit => self.quit(),
            AppEvent::Ls => {
                if matches!(self.mode, AppMode::Vault(_)) {
                    self.refresh_objects().await;
                } else {
                    self.refresh_vaults();
                }
            }
            AppEvent::Vaults => {
                self.mode = AppMode::Root;
                self.refresh_vaults();
            }
            AppEvent::Select { vault } => self.enter_vault(vault).await,
            AppEvent::New { path: Some(path) } => {
                match self.nimbus.new_vault(PathBuf::from(path)) {
                    Ok(()) => {
                        self.refresh_after_registration();
                        self.set_status_with_warnings("vault registered".to_string());
                    }
                    Err(e) => self.status = Some(e.to_string()),
                }
            }
            AppEvent::New { path: None } => self.creator = Some(CreatorApp::new()),
            AppEvent::Cd { path } => match self.nimbus.cd(path).await {
                Ok(()) => match self.nimbus.current_vault() {
                    Some(vault) => {
                        self.mode = AppMode::Vault(vault);
                        self.leave_directory();
                        self.refresh_objects().await;
                    }
                    None => self.show_vault_list(),
                },
                Err(e) => self.status = Some(e.to_string()),
            },
            AppEvent::Put { path, vault, dest } => {
                let planned = self.nimbus.plan_put(path, vault, dest, false);
                self.enqueue_plan(planned);
            }
            AppEvent::Get { path, vault, dest } => {
                let planned = self.nimbus.plan_get(path, vault, dest, false);
                self.enqueue_plan(planned);
            }
            AppEvent::Mkdir { path, vault } => {
                let planned = self.nimbus.plan_mkdir(path, vault);
                self.enqueue_plan(planned);
            }
            AppEvent::Touch { path, vault } => {
                let planned = self.nimbus.plan_touch(path, vault);
                self.enqueue_plan(planned);
            }
            AppEvent::Forget { vault } => match self.nimbus.forget_vault(vault) {
                Ok(()) => {
                    // Forgetting the vault being browsed drops us back to the root listing,
                    // since there's no longer anything under the cursor to be inside of.
                    if self.nimbus.current_vault().is_none() {
                        self.show_vault_list();
                    } else {
                        self.refresh_vaults();
                    }
                    self.status = Some("vault forgotten".to_string());
                }
                Err(e) => self.status = Some(e.to_string()),
            },
            AppEvent::Rename {
                path,
                new_name,
                vault,
            } => {
                let planned = self.nimbus.plan_rename(path, new_name, vault);
                self.enqueue_plan(planned);
            }
            AppEvent::Delete { path, vault, force } => {
                let planned = self.nimbus.plan_delete(path, vault, force);
                self.enqueue_plan(planned);
            }
            AppEvent::Cp {
                path,
                destination,
                vault,
            } => {
                let planned = self.nimbus.plan_cp(path, destination, vault, false);
                self.enqueue_plan(planned);
            }
            AppEvent::Mv {
                path,
                destination,
                vault,
            } => {
                let planned = self.nimbus.plan_mv(path, destination, vault, false);
                self.enqueue_plan(planned);
            }
            AppEvent::Push { vault } => {
                let planned = self.nimbus.plan_push(vault, false);
                self.enqueue_plan(planned);
            }
            AppEvent::Pull { vault } => {
                let planned = self.nimbus.plan_pull(vault, false);
                self.enqueue_plan(planned);
            }
        }
    }

    /// Submits a planned operation to the background queue. Plan errors and a full queue are
    /// reported in the status bar without touching clipboard or marks.
    fn enqueue_plan(&mut self, planned: anyhow::Result<JobOperation>) {
        match planned {
            Ok(operation) => {
                self.enqueue_operations(vec![operation], None);
            }
            Err(error) => self.status = Some(error.to_string()),
        }
    }

    /// Submits one job's operations; returns whether it was queued. On a full waiting queue the
    /// plain error goes to the status bar and every caller-held state stays as it was.
    fn enqueue_operations(
        &mut self,
        operations: Vec<JobOperation>,
        pending: Option<PendingPaste>,
    ) -> bool {
        match self.jobs.submit_batch(operations) {
            Ok(id) => {
                if let Some(pending) = pending {
                    self.paste_jobs.insert(id, pending);
                }
                self.status = None;
                true
            }
            Err(error) => {
                self.status = Some(error.to_string());
                false
            }
        }
    }

    /// Applies a progress or completion message from the background queue. Progress itself is
    /// read from the queue snapshot when the footer draws; a finish refreshes the listing and
    /// shows the plain-language outcome.
    async fn handle_job_event(&mut self, event: JobEvent) {
        if let JobEvent::Finished { id, snapshot } = event {
            self.finish_job(id, snapshot).await;
        }
    }

    async fn finish_job(&mut self, id: JobId, snapshot: JobSnapshot) {
        let outcome = snapshot.outcome.unwrap_or(JobOutcome::Cancelled);
        // Refresh first, like the old inline `report`: the mutation may have changed the
        // listing, and `refresh_objects` sets its own status that the outcome replaces below.
        if matches!(self.mode, AppMode::Vault(_)) {
            self.refresh_objects().await;
        }
        if let Some(pending) = self.paste_jobs.remove(&id)
            && pending.cut
            && matches!(outcome, JobOutcome::Succeeded { .. })
        {
            let still_same = self.clipboard.as_ref().is_some_and(|clipboard| {
                clipboard.cut
                    && clipboard
                        .entries
                        .iter()
                        .map(|entry| (&entry.vault, &entry.path))
                        .eq(pending.sources.iter().map(|(vault, path)| (vault, path)))
            });
            if still_same {
                self.clipboard = None;
            }
        }
        self.status = Some(match outcome {
            JobOutcome::Succeeded { verb, sync } => match sync {
                Some(report) => sync_status(&verb, &report),
                None => format!("{verb} ok"),
            },
            JobOutcome::Failed { error } => error,
            JobOutcome::Cancelled => "cancelled".to_string(),
        });
    }

    /// Esc in a vault listing: clear an active filter first, then cancel the running job if
    /// there is one, and only with neither in the way go up a directory.
    async fn escape_vault(&mut self) {
        if self.filter.is_some() {
            self.clear_filter();
        } else if !self.cancel_running_job().await {
            self.ascend().await;
        }
    }

    /// Requests cancellation of the running background job, showing that the request was made.
    /// Returns whether one was running; with none, callers fall back to their usual Esc action.
    async fn cancel_running_job(&mut self) -> bool {
        match self.jobs.cancel_running().await {
            Some(_) => {
                self.status = Some("cancelling — waiting for the current step to stop".to_string());
                true
            }
            None => false,
        }
    }

    /// Registers the vault the creator wizard just wrote a config for. A wizard that stopped
    /// without saving registers nothing, but a key file it kept is reported in the status bar.
    fn finish_creator_wizard(&mut self, outcome: CreatorOutcome) {
        if let Some(status) = unsaved_key_status(&outcome) {
            self.status = Some(status);
        }
        let Some(path) = outcome.config else {
            return;
        };
        match self.nimbus.new_vault(path) {
            Ok(()) => {
                self.refresh_after_registration();
                self.set_status_with_warnings("vault created".to_string());
            }
            Err(e) => self.status = Some(e.to_string()),
        }
    }

    /// Shows `message` in the status bar, followed by any warnings the core gathered while
    /// doing it (an exposed key file on a newly registered vault, say).
    fn set_status_with_warnings(&mut self, message: String) {
        self.status = with_warnings(Some(message), self.nimbus.take_warnings());
    }

    async fn enter_vault(&mut self, name: String) {
        if let Err(e) = self.nimbus.select(name.clone()) {
            self.status = Some(e.to_string());
            return;
        }
        self.mode = AppMode::Vault(name);
        self.leave_directory();
        self.refresh_objects().await;
    }

    async fn descend(&mut self, name: String) {
        if let Err(e) = self.nimbus.cd(Some(name)).await {
            self.status = Some(e.to_string());
            return;
        }
        self.leave_directory();
        self.refresh_objects().await;
    }

    /// Drops the per-directory view state on the way out. Marks name objects that only exist
    /// here, and a filter left applied silently hides things in the directory you land in.
    fn leave_directory(&mut self) {
        self.marked.clear();
        self.filter = None;
        self.filtering = false;
    }

    /// Returns to the vault list with no listing from the old vault left behind. Forgetting
    /// or reloading the vault being browsed clears core's position, and the old objects,
    /// marks and filter must not survive into the root view where they would point at a
    /// vault registration that no longer exists.
    fn show_vault_list(&mut self) {
        self.mode = AppMode::Root;
        self.leave_directory();
        self.objects.clear();
        self.visible.clear();
        self.object_state = ListState::default();
        self.refresh_vaults();
    }

    /// Refreshes the vault list after registering a config. If the registration replaced the
    /// vault being browsed, core dropped its position; leave that stale view for the vault
    /// list. Registering a different vault keeps the current vault view as it is.
    fn refresh_after_registration(&mut self) {
        if matches!(self.mode, AppMode::Vault(_)) && self.nimbus.current_vault().is_none() {
            self.show_vault_list();
        } else {
            self.refresh_vaults();
        }
    }

    /// Runs [`Self::open_object`] on whatever the cursor is on, for the keys (`e`, `r`) that only
    /// mean anything for a file. A directory says so rather than doing nothing, since a key that
    /// silently ignores you is indistinguishable from a broken one.
    async fn open_selected(&mut self, terminal: &mut DefaultTerminal, with: OpenWith) {
        match self.selected_object().cloned() {
            Some(Object::Leaf { name, id, .. }) => self.open_object(name, id, terminal, with).await,
            Some(Object::Branch { name, .. }) => {
                self.status = Some(format!("{name} is a directory"));
            }
            _ => {}
        }
    }

    /// Fetches a `Leaf`'s bytes into a temp file and hands it to whatever `with` asks for: the
    /// OS's file-association opener, a text editor, or the file itself as a program. Once
    /// whatever it launched exits, any edit made to the temp copy is written back to the object's
    /// origin — except for [`OpenWith::Run`], where there was never an edit to capture.
    async fn open_object(
        &mut self,
        name: String,
        id: ObjectId,
        terminal: &mut DefaultTerminal,
        with: OpenWith,
    ) {
        // Taken *before* the bytes, so a change landing between the two shows up as a
        // conflict at save time rather than being missed.
        let opened = match self.nimbus.fresh_object(id.clone()).await {
            Ok(object) => object,
            Err(e) => {
                self.status = Some(e.to_string());
                return;
            }
        };
        let bytes = match self.nimbus.fetch_object_bytes(id.clone()).await {
            Ok(bytes) => bytes,
            Err(e) => {
                self.status = Some(e.to_string());
                return;
            }
        };

        // The name comes from the vault's origin; joined unchecked, `../x` would write the
        // fetched bytes outside the temp directory.
        if let Err(e) = nimbus_vault::object::validate_name(&name) {
            self.status = Some(e.to_string());
            return;
        }
        // A private directory, not a predictable `/tmp/nimbus-tui-<pid>`: another user could
        // read the copy there, or plant a symlink for this write to follow.
        let path = match self.scratch_dir() {
            Ok(dir) => dir.join(&name),
            Err(e) => {
                self.status = Some(format!("couldn't create a temp directory: {e}"));
                return;
            }
        };
        if let Err(e) = std::fs::write(&path, &bytes) {
            self.status = Some(e.to_string());
            return;
        }

        // Checked before the terminal is handed over, so a document hit with `r` by mistake gets
        // a message that says what's wrong instead of a bare `Exec format error` from the kernel.
        if with == OpenWith::Run && !nimbus_core::opener::is_executable(&bytes, &path) {
            self.status = Some(format!(
                "{name} isn't a program — no shebang line or native binary header"
            ));
            return;
        }

        // None of the branches below is guaranteed to detach from the terminal: a desktop entry
        // can have `Terminal=true` (common for CLI tools — nvim's own .desktop ships with it) and
        // without a terminal-emulator wrapper available, `xdg-open` et al. fall back to execing
        // it attached straight to our controlling tty, same as `$EDITOR` and a run program always
        // do. So they all get the same treatment: suspend our own input thread and release raw
        // mode/alt screen first, and only reclaim them once the child has exited.
        self.events.suspend();
        ratatui::restore();

        let launch = match with {
            OpenWith::Run => match nimbus_core::opener::run_executable(&path) {
                Ok(status) => {
                    crate::opener::wait_for_key();
                    Launch::Ran(if status.success() {
                        format!("ran {name}")
                    } else {
                        format!("{name} exited with {status}")
                    })
                }
                Err(e) => Launch::Failed(format!("couldn't run {name}: {e}")),
            },
            OpenWith::Handler => {
                if nimbus_core::opener::try_os_open(&path) {
                    Launch::HandedOff
                } else {
                    launch_editor(&path)
                }
            }
            OpenWith::Editor => launch_editor(&path),
        };

        *terminal = ratatui::init();
        self.events.resume();

        // Running a program isn't editing it: the bytes on disk are the ones we fetched, and
        // anything it produced went wherever it wrote it. There's nothing to save back.
        self.status = match launch {
            Launch::Ran(outcome) => {
                let _ = std::fs::remove_file(&path);
                Some(outcome)
            }
            Launch::Failed(failure) => Some(failure),
            Launch::Waited(note) => {
                let saved = self.write_back(&name, &opened, &path, &bytes, false).await;
                match (saved, note) {
                    (Some(saved), Some(note)) => Some(format!("{saved} ({note})")),
                    (saved, note) => saved.or(note),
                }
            }
            Launch::HandedOff => self.write_back(&name, &opened, &path, &bytes, true).await,
        };
    }

    /// Saves the temp copy at `path` back to the object it came from, if whatever opened it
    /// actually changed the bytes. Returns the status message to show.
    ///
    /// Detecting the change by content (rather than always uploading) keeps a plain "look at
    /// this file" from rewriting it — which for some origins would be a real write with a new
    /// modification time, enough to make the next `push`/`pull` think it diverged.
    async fn write_back(
        &mut self,
        name: &str,
        opened: &Object,
        path: &std::path::Path,
        original: &[u8],
        os_opened: bool,
    ) -> Option<String> {
        let updated = match std::fs::read(path) {
            Ok(updated) => updated,
            Err(e) => return Some(format!("couldn't read back {name}: {e}")),
        };

        if updated == original {
            // `xdg-open`/`open` usually hand off to a GUI app and return immediately, so an
            // unchanged file here doesn't mean the user is done with it — say so rather than
            // implying the edit was captured.
            return Some(if os_opened {
                format!("opened {name} — edits made after this won't be saved back")
            } else {
                let _ = std::fs::remove_file(path);
                format!("closed {name} — unchanged")
            });
        }

        match self.nimbus.save_edit(opened, updated).await {
            Ok(SaveOutcome::Saved { .. }) => {
                if !os_opened {
                    let _ = std::fs::remove_file(path);
                }
                self.refresh_objects().await;
                Some(format!("saved {name}"))
            }
            Ok(SaveOutcome::ChangedMeanwhile) => {
                // Keep the edit: the scratch directory would be deleted on exit, so take it
                // out of `TempDir`'s hands and point the user at it.
                if let Some(dir) = self.scratch.take() {
                    let _ = dir.keep();
                }
                Some(format!(
                    "{name} changed in the vault while you were editing — not saved; your \
                     version is at {}",
                    path.display()
                ))
            }
            Err(e) => {
                if let Some(dir) = self.scratch.take() {
                    let _ = dir.keep();
                }
                Some(format!(
                    "couldn't save {name}: {e} — your version is at {}",
                    path.display()
                ))
            }
        }
    }

    /// The private scratch directory for opened objects, created on first use.
    fn scratch_dir(&mut self) -> std::io::Result<std::path::PathBuf> {
        if self.scratch.is_none() {
            self.scratch = Some(nimbus_core::opener::private_scratch_dir("nimbus-tui-")?);
        }
        Ok(self
            .scratch
            .as_ref()
            .map(|d| d.path().to_path_buf())
            .unwrap_or_default())
    }

    async fn ascend(&mut self) {
        if self.nimbus.pwd() == "/" {
            if let Err(e) = self.nimbus.cd(None).await {
                self.status = Some(e.to_string());
                return;
            }
            self.mode = AppMode::Root;
            self.leave_directory();
            self.objects.clear();
            self.visible.clear();
            self.object_state = ListState::default();
            return;
        }
        if let Err(e) = self.nimbus.cd(Some("..".to_string())).await {
            self.status = Some(e.to_string());
            return;
        }
        self.leave_directory();
        self.refresh_objects().await;
    }

    fn refresh_vaults(&mut self) {
        self.vaults = self.nimbus.vault_names();
        if self
            .vault_state
            .selected()
            .is_none_or(|i| i >= self.vaults.len())
        {
            self.vault_state
                .select((!self.vaults.is_empty()).then_some(0));
        }
    }

    async fn refresh_objects(&mut self) {
        match self.nimbus.list_cwd().await {
            Ok(objects) => {
                self.objects = objects;
                // Anything marked that the refresh removed (deleted, moved, renamed) would
                // otherwise stay marked forever and be silently included in the next bulk op.
                let present: HashSet<String> = self.objects.iter().map(Object::get_name).collect();
                self.marked.retain(|name| present.contains(name));
                self.apply_view();
                self.status = None;
            }
            Err(e) => self.status = Some(e.to_string()),
        }
    }

    /// Recomputes [`Self::visible`] from `objects` — dropping what the filter and hidden-file
    /// setting exclude, then ordering by the current sort — and keeps the cursor on the same
    /// object across the change where it still exists.
    pub fn apply_view(&mut self) {
        let previously_selected = self.selected_object().map(Object::get_name);
        let needle = self.filter.as_ref().map(|f| f.to_lowercase());

        let mut visible: Vec<usize> = (0..self.objects.len())
            .filter(|&i| {
                let name = self.objects[i].get_name();
                if !self.show_hidden && name.starts_with('.') {
                    return false;
                }
                match &needle {
                    Some(needle) => name.to_lowercase().contains(needle.as_str()),
                    None => true,
                }
            })
            .collect();

        visible.sort_by(|&a, &b| {
            let (a, b) = (&self.objects[a], &self.objects[b]);
            // Directories first, always — and never reversed, so `S` flips the ordering within
            // each group rather than burying every directory at the bottom.
            match (a, b) {
                (Object::Branch { .. }, Object::Leaf { .. }) => return std::cmp::Ordering::Less,
                (Object::Leaf { .. }, Object::Branch { .. }) => return std::cmp::Ordering::Greater,
                _ => {}
            }
            let ordering = match self.sort {
                SortKey::Name => std::cmp::Ordering::Equal,
                SortKey::Size => meta_size(a).cmp(&meta_size(b)),
                SortKey::Modified => meta_modified(a).cmp(&meta_modified(b)),
            };
            // Name is the tie-break for every key, so equal sizes/timestamps still come out in
            // a stable, readable order rather than whatever the origin happened to list.
            let ordering = ordering.then_with(|| a.get_name().cmp(&b.get_name()));
            if self.sort_reverse {
                ordering.reverse()
            } else {
                ordering
            }
        });

        self.visible = visible;

        let restored = previously_selected.and_then(|name| {
            self.visible
                .iter()
                .position(|&i| self.objects[i].get_name() == name)
        });
        self.object_state = ListState::default();
        self.object_state.select(match restored {
            Some(index) => Some(index),
            None if self.visible.is_empty() => None,
            None => Some(0),
        });
    }

    /// The object under the cursor, if any.
    pub fn selected_object(&self) -> Option<&Object> {
        let index = self.object_state.selected()?;
        self.objects.get(*self.visible.get(index)?)
    }

    /// What a bulk operation should act on: everything marked, or the cursor when nothing is.
    fn targets(&self) -> Vec<Object> {
        if self.marked.is_empty() {
            return self.selected_object().cloned().into_iter().collect();
        }
        // Taken in display order rather than `marked`'s (a `HashSet`, so arbitrary), which is
        // what makes a multi-object status message match what's on screen.
        self.visible
            .iter()
            .map(|&i| &self.objects[i])
            .filter(|object| self.marked.contains(&object.get_name()))
            .cloned()
            .collect()
    }

    /// Marks or unmarks the object under the cursor and steps down, so a run of objects can be
    /// selected by holding space.
    fn toggle_mark(&mut self) {
        let Some(name) = self.selected_object().map(Object::get_name) else {
            return;
        };
        if !self.marked.remove(&name) {
            self.marked.insert(name);
        }
        self.select_next(Selector::Object);
    }

    fn select_previous(&mut self, selector: Selector) {
        let (state, len) = self.selector_parts(selector);
        if len == 0 {
            return;
        }
        let i = match state.selected() {
            Some(0) | None => len - 1,
            Some(i) => i - 1,
        };
        state.select(Some(i));
    }

    fn select_next(&mut self, selector: Selector) {
        let (state, len) = self.selector_parts(selector);
        if len == 0 {
            return;
        }
        let i = match state.selected() {
            Some(i) if i + 1 < len => i + 1,
            _ => 0,
        };
        state.select(Some(i));
    }

    fn selector_parts(&mut self, selector: Selector) -> (&mut ListState, usize) {
        match selector {
            Selector::Vault => (&mut self.vault_state, self.vaults.len()),
            Selector::Object => (&mut self.object_state, self.visible.len()),
        }
    }

    /// Handles the tick event of the terminal.
    pub fn tick(&self) {}

    /// Set running to false to quit the application.
    pub fn quit(&mut self) {
        self.mode = AppMode::Quit;
    }
}

#[derive(Clone, Copy)]
enum Selector {
    Vault,
    Object,
}

/// An object's size, for sorting. Directories report whatever the origin gave them, which is
/// rarely meaningful, so they're pinned to 0 — they're grouped separately anyway.
fn meta_size(object: &Object) -> u64 {
    match object {
        Object::Branch { .. } | Object::Root { .. } => 0,
        _ => object.get_meta().and_then(|meta| meta.size).unwrap_or(0),
    }
}

/// An object's modification time, for sorting. Objects whose origin doesn't report one sort as
/// oldest rather than being dropped from the ordering.
fn meta_modified(object: &Object) -> chrono::DateTime<chrono::Utc> {
    object
        .get_meta()
        .and_then(|meta| meta.modified)
        .unwrap_or(chrono::DateTime::UNIX_EPOCH)
}

/// The status-bar line for a finished push/pull. Each conflict is named with its own reason;
/// they aren't all "newer at the destination". The `--force` hint appears only when one of them
/// can be forced. The TUI's `:push`/`:pull` have no force option, so the hint points at the CLI.
pub fn sync_status(verb: &str, report: &nimbus_vault::vault::SyncReport) -> String {
    let mut status = format!(
        "{verb}: {} copied, {} unchanged",
        report.copied.len(),
        report.unchanged
    );
    if !report.conflicts.is_empty() {
        let skipped: Vec<String> = report
            .conflicts
            .iter()
            .map(|c| format!("{} ({})", c.id, c.reason))
            .collect();
        status.push_str(&format!("; left as is: {}", skipped.join(", ")));
        if report.has_forceable_conflicts() {
            status.push_str(" — `nimbus push/pull --force` overwrites the newer ones");
        }
    }
    status
}

#[cfg(test)]
#[path = "tests/app.rs"]
mod tests;
