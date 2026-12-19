# nimbus-tui

A ranger-style terminal file manager over nimbus vaults: a list of registered vaults, and inside
each one a browsable object tree, backed by any [`nimbus-vault`](https://github.com/PeachGB/nimbus/tree/main/crates/vault) origin — a local
directory, an HTTP API, a shell command, or another vault. Every operation goes through
[`nimbus-core`](https://github.com/PeachGB/nimbus/tree/main/crates/core)'s `App`, so the TUI and [`nimbus-cli`](https://github.com/PeachGB/nimbus/tree/main/crates/cli) do the same things by the
same code path.

> New in 0.4.0 (unreleased): vaults on S3-compatible buckets, and encrypted vaults. Until then, build from a checkout: `cargo install --path crates/tui`

```sh
cargo install nimbus-tui   # from crates.io — then: nimbus-tui
cargo run -p nimbus-tui    # or, from a checkout of the workspace
```

![nimbus-tui's vault list](https://raw.githubusercontent.com/PeachGB/nimbus/main/pictures/nimbus-tui-vaults.png)

The vault list comes up first: every registered vault, with the root-level keybinding hints along
the bottom. Entering one shows its objects with size and modified-time columns, directories
grouped first and accented so they read at a glance.

![browsing cmd-vault, a vault backed by shell commands](https://raw.githubusercontent.com/PeachGB/nimbus/main/pictures/nimbus-tui-cmd-vault.png)

Which backend a vault happens to use stops mattering at that point. The one above is a
`command` origin — a POSIX script answers `list` and `get`, a `cat` reads an object, an `rm`
deletes one — and it browses exactly like the local directory below it.

## Just a file manager

![browsing LOCAL, with README.txt on the clipboard](https://raw.githubusercontent.com/PeachGB/nimbus/main/pictures/nimbus-tui-local.png)

Nothing has to be configured first. `LOCAL` is your own filesystem, registered automatically and
rooted at `$HOME` (`default_local_vault` and `local_vault_path` in `nimbus-core`'s
`cli_config.toml` change both), so a fresh install is already a working terminal file manager:
navigate, mark, copy, move, rename, create, delete, sort, filter, open files in `$EDITOR`, run
them. Every key below works inside `LOCAL` with no vault registered at all.

Registering vaults is what turns it into a sync tool, and it's opt-in — add one when there's
somewhere else the files should go. `default_local_vault = false` goes the other way and keeps it
off your filesystem entirely.

> New in 0.4.0 (unreleased): long operations run from a bounded background queue with a
> progress bar, and `Esc` cancels the running job. Until then, build from a checkout:
> `cargo install --path crates/tui` (or `cargo run -p nimbus-tui`).

## Keys

### Navigation

| Key | Does |
|-----|------|
| `↑`/`↓` or `k`/`j` | move the selection |
| `→`/`Enter` or `l` | enter a vault or directory, or open a file |
| `←` or `h` | go up a directory, or back to the vault list |
| `Esc` | cancel the running background job, or clear a filter / close a prompt; otherwise go up (on the vault list, quit when nothing is running) |
| `q` / `Ctrl-C` | quit |

### Opening files

| Key | Does |
|-----|------|
| `→`/`Enter` or `l` | open with the OS's default application |
| `e` | open in `$EDITOR`, whatever the OS would have picked |
| `r` | run the file as a program |

See [Opening files](#opening-files-1) for what each one does with the temp copy.

### Selecting

| Key | Does |
|-----|------|
| `Space` | mark/unmark the object, and step down |
| `/` | filter the listing as you type |
| `Esc` | clear the filter (then: go up a directory) |

Copy, cut and delete act on **every marked object at once**, or on the object under the cursor
when nothing is marked. Marks and filters are dropped when you leave the directory.

### Copy & move

| Key | Does |
|-----|------|
| `y` | yank (copy) the marked objects, or the cursor |
| `d` | cut the marked objects, or the cursor |
| `p` | paste into the directory you're browsing |

> New in 0.4.0 (unreleased): the registration check below, and safer moves between vaults. When
> the released 0.3.0 moves by copying, it deletes the whole source afterwards, including files
> added to it in the meantime. Until then, build from a checkout: `cargo install --path crates/tui`

The clipboard remembers each yanked entry with the vault **registration** it came from and its
path inside that vault, so navigating to a **different vault** before pasting is what makes a
cross-vault copy or move. That binding matters: if a vault is forgotten and another is registered
under the same name before you paste, the paste is refused with `vault '<name>' was forgotten or
replaced after this was planned — nothing was changed` and neither vault is touched. Forgetting
a vault does not clear the clipboard. Directories are copied recursively.

While something is held, the footer leads with `[copy: <what>]` or `[cut: <what>]` — the pending
`p` is the one piece of state you can't see anywhere else in the list, and it survives walking
out of the vault you yanked from, which is exactly when you need reminding of it.

### Create, rename & delete

| Key | Does |
|-----|------|
| `a` | add a directory here |
| `t` | add an empty file here |
| `c` / `F2` | rename the selected object |
| `x` / `Del` | delete marked objects, or the cursor — asks first |

A confirmed delete remembers whether each object was a file or a folder: if the path has
changed kind by the time the queued delete runs (a file replaced by a folder, say), that
object is left alone, the error says why, and the rest of that delete stops there.

`c` opens a prompt pre-filled with the object's **current** name, so a rename is an edit rather
than a retype — changing an extension or adding a suffix costs a few keys. `Enter` applies it,
`Esc` abandons it, and submitting the name unchanged is a silent no-op rather than an error.
In filesystem vaults on Linux, Windows and macOS, rename refuses an occupied destination
even if another writer claimed it after Nimbus checked the folder.

`a` and `t` pre-fill the `:` command line instead: a new object's name has to be typed from
scratch either way, so there'd be nothing for a dedicated prompt to offer.

Deleting a directory takes everything inside it. There is **no trash and no undo** — the `y`/`N`
confirmation is the only thing between you and a gone directory.

### View

| Key | Does |
|-----|------|
| `s` / `S` | cycle the sort key (name → size → modified) / reverse the order |
| `.` | show or hide dot-prefixed names |
| `R` | reload the listing from the origin |

Directories always sort before files, whichever key and direction you pick — `S` reverses within
each group rather than burying every directory at the bottom.

### Other

| Key | Does |
|-----|------|
| `n` | create a vault with the setup wizard |
| `x` (on the vault list) | stop tracking a vault |
| `:` | open the command line |
| `?` | toggle the help overlay |

Forgetting a vault only unregisters it — its config file and everything in its origin are left
where they are.

Registering a vault again from the same config path reloads it. If it is the vault you are
browsing, the view returns to the vault list with its listing, marks and any filter cleared,
since the old listing belonged to the previous registration. Registering a different vault
leaves the current vault view as it is.

## The `:` command line

`:` accepts the same commands as `nimbus-cli`, with the same syntax:

```
:mkdir docs
:rename notes.txt journal.md
:cp notes.txt backup:/inbox
:delete old.txt --force
:push backup
```

The grammar *is* `AppEvent` (in `event.rs`), which derives `clap::Subcommand` — so the command
line, the keybindings, and the help overlay's COMMANDS section all come from one definition and
can't drift apart. `:help` (or `?`) opens the overlay; it's intercepted before clap, which would
otherwise render help as a parse *error* whose multi-line text is unreadable in a one-line status
bar.

## Background jobs

Long operations run in the background instead of freezing the screen. When you press `p` to
paste or submit `:put`, `:get`, `:cp`, `:mv`, `:mkdir`, `:touch`, `:rename`, `:delete`, `:push` or
`:pull`, the operation is resolved against the session now, placed on a first-in-first-out queue
and run as a `tokio` task on the lock-free `AppHandle`. A pasted entry keeps the source vault
binding captured when you yanked it, while the destination is the vault and directory you're in
at paste time; every other operation binds each vault it touches (including `LOCAL` for
`put`/`get`/`push`/`pull`) to the registration that is open then. You can keep browsing,
filtering and marking while it works; navigating elsewhere doesn't retarget a queued or running
operation. Forgetting a vault and registering another under the same name (or re-registering it)
makes a paste from that yanked entry refuse immediately with `vault '<name>' was forgotten or
replaced after this was planned — nothing was changed`, leaving the clipboard, both vaults and
the destination untouched; a job already queued for the vault refuses with the same message when
it runs. A new action planned after re-registration binds the replacement and runs normally, with
`put`/`get` paths checked against the replacement's local root. Only one job runs at a time and
up to 16 more can wait (`nimbus_core::queue::MAX_QUEUED_JOBS`); a further action is refused with
a plain message and leaves the clipboard and marks untouched.

The footer shows a progress bar for the running job, with its percentage from byte totals when
they're known or from the file count when byte sizes are unknown (plain `working` until any total
is known), the current file and how many jobs are queued. A confirmation, `:` command, filter or
rename prompt still takes the footer over while it's open. When a job finishes the visible
listing refreshes and the status bar says what happened (`copied ok`, `moved ok`, the origin's
error, or `cancelled`). The last 20 finished jobs are kept in the queue history.

`Esc` cancels the running job when no higher-priority prompt or overlay is open (a pending
confirmation, the `:` line, the `/` filter, the rename prompt and the help overlay consume `Esc`
first; `←`/`h` still just navigate back). The status says `cancelling` until the job stops, then
`cancelled`. Quitting (`q`/Ctrl-C, or `Esc` on the vault list with nothing running) cancels any
queued jobs and the running one and waits for its cleanup before leaving the terminal, so it
can't abort a write part-way; the same cleanup runs and the error is returned if drawing the
screen or reading input fails. Cancelling copies and moves checks between files, for each stream
chunk and again after the final chunk before reporting success or starting to remove a move's
source, so the existing partial-copy cleanup runs and a move cancelled during the copy leaves
its source intact. Once a move starts removing the source it finishes that walk rather than
stopping halfway. Each file in a folder is re-read just before it is copied (one extra `get` per
file), so an edit made after the folder was listed is copied with its own modification time and
the source file is still removed. Items added to the source after the listing, or edited after
they were re-read, are kept and reported as a partial completion. A queued job cancelled before
it starts never runs, and jobs waiting behind a cancelled one carry on in order. Paste runs its entries as one job that stops at the first
failure; a cut clipboard clears only when the whole batch succeeds. Confirming a delete of
several marked objects is likewise one job, accepted or refused as a whole.

Limits:

- `push`/`pull` can be cancelled while queued or while waiting for the write gate, but not
  partway through a sync: `Vault`'s sync API has no progress or cancellation hook.
- `delete` and a native `rename` are single origin calls, so they stop only if cancelled before
  that call starts. A rename that falls back to copy-then-delete is cancellable like any copy
  until it starts removing the old name.
- `put`/`get`/`cp`/`mv` and upload/download copy the file or tree while checking the cancellation
  token; they are not interrupted inside a single blocking origin call such as an HTTP request.

## Paths

| Spec | Means |
|------|-------|
| `notes.txt` | relative to the directory you're in |
| `/docs/notes.txt` | absolute within the current vault |
| `backup:/inbox` | the vault named `backup`, from its root |

A `vault:` prefix is what tells a vault apart from a directory of the same name — `docs` is
always a path, `docs:` is always the vault. A prefix is only recognised when it names a
registered vault, so an object whose name happens to contain a colon still resolves as a path.

`cp`/`mv` take either an existing directory (the object keeps its name) or a path that doesn't
exist yet (it lands under that new name). An existing *file* as the destination is refused rather
than overwritten.

## Opening files

All three keys fetch the file to a temp copy first; they differ in what they hand it to.
The copy keeps the object's name, so on Windows an object whose name contains a reserved
character such as `|` cannot be opened: the fetch fails with a plain error before any app is
chosen.

`Enter` uses the OS default handler (`xdg-open` on Linux, `open` on macOS, `ShellExecuteW` on
Windows), falling back to `$EDITOR` (then
`$VISUAL`, then `vi`/`notepad`) when there's no working association. `e` skips the association and
goes straight to that same editor — the answer for a file the OS would rather give to a GUI app,
or has no answer for at all. On exit, any edit from either is **written back** to the object's
origin.

`r` runs the file itself. The temp copy is chmod'd `+x` first (a vault stores bytes and names, not
permission bits, so it never arrives executable), and the program inherits the terminal and the
TUI's working directory — so whatever it writes relative to the cwd lands where you started
nimbus, not buried beside the temp copy. When it exits, its output is held on screen until you
press a key; reclaiming the alt screen would otherwise wipe it. Running a program is not editing
it, so nothing is written back — the status line reports `ran X` or `X exited with <status>`.

Before handing over the terminal, `r` checks that the bytes are something this machine can
actually execute: a `#!` shebang line, or a native binary for *this* platform (ELF on Linux,
Mach-O on macOS, `.exe`/`.com` with an `MZ` header plus `.bat`/`.cmd` on Windows). A document, or
a binary built for another OS, gets `X isn't a program` instead of a bare `Exec format error` from
the kernel — and isn't made executable on the way. On Windows a `.bat`/`.cmd` is run through
`cmd.exe` with its path quoted and each `%` escaped, so `&`, `|` and `%` in the downloaded name
stay literal.

None of the three is guaranteed to detach from the terminal — a `.desktop` entry can carry
`Terminal=true` (nvim's ships with it), and without a terminal-emulator wrapper `xdg-open` execs
it straight onto the controlling tty, exactly as `$EDITOR` and a run program always do. So they
all get the same treatment: the event thread is suspended and raw mode/alt screen released before
spawning, then reclaimed once the child exits. Without that, the TUI and the child fight over the
same stdin and the terminal appears to hang.

Write-back compares content rather than uploading unconditionally, because a plain "look at this
file" would otherwise rewrite it with a new modification time — enough to make the next
`push`/`pull` think it diverged. The object's metadata is captured when it's opened, and the save
is refused if it changed in the vault meanwhile (another device, a sync, another editor): writing
anyway would silently discard that change. The outcomes:

- `saved X` — the bytes changed and were written back.
- `X changed in the vault while you were editing — not saved; your version is at <path>` — nothing
  was overwritten, and your edited copy is kept at that path (it survives exiting the TUI).
- `closed X — unchanged` — the editor exited and nothing changed.
- `opened X — edits made after this won't be saved back` — the OS opener handed off to a GUI app
  and returned immediately, so there is genuinely nothing left to capture.

Temp copies live in a private (`0700`) directory created with `tempfile`, not a predictable
`/tmp/nimbus-tui-<pid>`, so other users can't read them or plant a symlink there. Each copy is
deleted once its edit is saved or abandoned, and the whole directory goes when the TUI exits.
A copy handed to a GUI opener is kept until then, since the app may still be reading it.

How the editor exited is a **note, not a failure** — `saved X (editor exited with exit status: 1)`.
Editors exit non-zero for reasons that say nothing about whether the file was written (vim's
`:cq`, a wrapper script passing something else's status through, a signal), and what goes back to
the vault is decided by what's on disk. The one real failure is an editor that never started.

`r` is outside all of that: it reports `ran X`/`X exited with <status>` and never writes back.

## Job control

Everything the TUI launches is in this process's group, so the terminal's signals arrive here too
— and the default action for most of them is to die quietly behind the editor you were typing at.
`event.rs` watches for that:

- **Ctrl-C / Ctrl-\\ at a child** (SIGINT/SIGQUIT) are dropped while a child holds the terminal.
  With no child up they're an outside `kill -INT`, and quit properly. The TUI's own Ctrl-C never
  gets here: raw mode delivers it as a key event, not a signal.
- **Ctrl-z then `fg`** (SIGCONT) means claiming the terminal again — being stopped doesn't ask
  first, so raw mode and the alt screen were left to whatever took over. While a child is up,
  `fg` continues it too, and reclaiming here would take the terminal out from under it.
- **SIGTSTP is deliberately not caught.** Stopping is what should happen on Ctrl-z — it's what
  hands the shell back its prompt. Intercepting it would leave the job half-stopped, with the
  terminal owned by something that isn't listening.

## What's here

- **`app.rs`** — `App`: the state machine. Holds the `nimbus-core::App`, the vault/object
  listings, the clipboard, marks, filter, sort, any pending confirmation or embedded wizard, and
  the `nimbus_core::queue::JobQueue` plus its event receiver. It opens on its own vault picker, so
  it deliberately doesn't call `restore_session()` — and `nimbus-core`'s `save()` leaves an
  unrestored session untouched, so browsing here doesn't wipe where
  [`nimbus-cli`](https://github.com/PeachGB/nimbus/tree/main/crates/cli) was standing.
  `visible: Vec<usize>` indexes into `objects` and is what the list selects against, so the
  filter and sort work without disturbing what the vault actually reported; anything reading the
  selection must go through `selected_object()`. Mutating `AppEvent`s are resolved with
  `nimbus.plan_*` (capturing each vault's registration binding) and queued; job completions
  refresh the listing and set the status, and `Esc` cancels the running job.
- **`event.rs`** — `AppEvent` (the command grammar, see above) and `EventHandler`: the
  tick + crossterm event thread, with `suspend`/`resume` for handing the terminal to a child, and
  the signal watcher behind [Job control](#job-control). Its channel is a `tokio` channel, so
  `App::handle_events` waits on terminal and background-job events together without blocking a
  runtime worker thread.
- **`command.rs`** — parses a typed `:` line into an `AppEvent` via clap, and generates the help
  overlay's command list from the same definitions.
- **`ui.rs`** — header, footer and help overlay. The footer is built by `footer_lines()` and the
  layout asks it for its height first, so a long error wraps across up to four lines instead of
  being truncated at the terminal edge; when a job is running its progress bar, current file and
  queued count sit above those lines as a fifth row, after every modal prompt.
- **`ui/widgets/`** — the vault and object lists, including the size/modified columns, mark
  indicators, and middle-eliding name truncation (which keeps a file's extension visible).
- **`opener.rs`** — `wait_for_key`, which holds the terminal after a program run with `r` until
  a key is pressed. Executable sniffing and launching, the OS-default opener, the `$EDITOR`
  fallback and the private scratch directory are shared with the other frontends, in
  [`nimbus_core::opener`](https://github.com/PeachGB/nimbus/tree/main/crates/core#whats-here).

The vault creation wizard ([`nimbus-creator`](https://github.com/PeachGB/nimbus/tree/main/crates/creator)) is driven from this crate's own event
loop rather than its blocking `run()` entry point, so the two never compete for terminal input.

## Marks are names, not indices

`App::marked` is a `HashSet<String>` of object *names*. A refresh renumbers the list but doesn't
rename its contents, so indices would silently come to mean different objects after any mutation.
`refresh_objects` also prunes marks for objects that vanished, or a deleted-then-recreated name
would quietly rejoin the next bulk operation.

## Known limits

- **Background jobs have the limits above:** one runs at a time, 16 may wait, `push`/`pull`
  can't be interrupted mid-sync, and `delete`/native renames only cancel before their single
  origin call starts. Progress updates are coalesced/bounded rather than queueing up.
- `fetch_object_bytes` collects `Origin::fetch`'s stream into one `Vec<u8>` rather than
  streaming it to the temp copy, so opening a large file costs its full size in memory.
- No undo and no trash.

## Testing against other origins

To drive it against origins other than a plain filesystem, see
[`crates/cli/test/`](https://github.com/PeachGB/nimbus/blob/main/crates/cli/test/README.md), which holds a vault config for several origin types (`crypt` included; `fs`,
`http`, `command`, and a vault wrapping another vault; the `s3` origin is exercised in `nimbus-vault`'s tests against an in-memory store and a fake HTTP S3 server) along with reference `http`/`command`
origin implementations. Their paths are relative to each config file, so they work from any directory.

## License

Licensed under either of [Apache License, Version 2.0](https://github.com/PeachGB/nimbus/blob/main/crates/tui/LICENSE-APACHE) or
[MIT license](https://github.com/PeachGB/nimbus/blob/main/crates/tui/LICENSE-MIT) at your option — the same terms as the rest of the workspace.
