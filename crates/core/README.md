# nimbus-core

Session/vault-management logic shared by nimbus's frontends ([`nimbus-cli`](https://github.com/PeachGB/nimbus/tree/main/crates/cli),
[`nimbus-tui`](https://github.com/PeachGB/nimbus/tree/main/crates/tui) and [`nimbus-gui`](https://github.com/PeachGB/nimbus/tree/main/crates/gui)). Owns the `App` — registered vaults, the current vault/working directory,
and the local staging vault — plus the on-disk config `App` is built from. Frontends drive it
through `App`'s methods and are responsible for their own input/output loop; `nimbus-core` has no
terminal/UI code of its own.

`App` is deliberately **single-user**: it holds one vault registry, one current vault/folder,
one `LOCAL` root and one session file. A server that serves many people from one process keeps
one `App` per authenticated identity behind its own lock ([`SessionManager`](#a-server-with-several-users)),
and a frontend that wants browsing to stay responsive while a transfer runs uses
[`AppHandle`](#apphandle-and-concurrent-browsing) for lock-free reads and per-user serialised writes.

> New in 0.4.0 (unreleased): `SessionManager` and `AppHandle`. Until then, build from a checkout
> with `cargo build --workspace`, or depend on `nimbus-core = { path = "crates/core" }`.

> New in 0.4.0 (unreleased). Until then, build from a checkout: `cargo install --path crates/gui`

> New in 0.4.0 (unreleased): sync picks up content hashes from origins, edits clear a stale hash before writing, and `save_edit` includes the hash in its version check. Until then, build from a checkout: `cargo build --workspace`, or depend on `nimbus-core = { path = "crates/core" }`.

> New in 0.4.0 (unreleased): the shared background job queue (`queue::JobQueue`), resolved
> operation plans (`App::plan_put` and siblings), registration-bound vault references
> (`VaultRef`, `RegistrationId`, `VaultRegistration`, `is_stale_registration`), and cooperative
> transfer cancellation (`CancelToken`, `Cancelled`). Until then, build from a checkout:
> `cargo build --workspace`, or depend on `nimbus-core = { path = "crates/core" }`.

```bash
cargo add nimbus-core
```

## Where this sits

[`nimbus-vault`](https://github.com/PeachGB/nimbus/tree/main/crates/vault) is the foundation — the vault/origin model, the only code that reaches a
backend, and what everything else in the workspace is built on. This crate is the layer above
it: the reusable core of the *applications* built on that model, meaning everything a nimbus
frontend does that isn't drawing to a screen.

Concretely, that's a registry of named vaults, which one is selected and where you are inside
it, the `vault:path` spec that addresses any object in any of them, one implementation of each
command (`cd`, `ls`, `cp`, `mv`, `put`, `get`, `mkdir`, `rename`, `delete`, `push`, `pull`), and
the session file carrying all of it between runs.

[`nimbus-cli`](https://github.com/PeachGB/nimbus/tree/main/crates/cli), [`nimbus-tui`](https://github.com/PeachGB/nimbus/tree/main/crates/tui) and [`nimbus-gui`](https://github.com/PeachGB/nimbus/tree/main/crates/gui) share this registry and session. `App`
accommodates them by exposing two overlapping surfaces: the command methods above, mirroring what a user
types, and data-returning ones (`vault_names`, `list_cwd`, `fetch_object_bytes`,
`write_object_bytes`) for a frontend that renders rather than prints. Another frontend — a web
UI, an editor plugin — starts here for the same reason.

## Build a frontend on it

If that's what you're here for: please do, it's the reason this crate is split out at all.

A frontend owes `App` two things — an input loop, and something that displays a `Vec<Object>`.
Everything under that line already exists and is shared: resolving a `vault:path` to an object,
streaming bytes between two unrelated origins, the local-vault boundary, the vault registry,
session persistence. Nothing here assumes a terminal or pulls in one, so a GUI or an HTTP
service is as ordinary a consumer as another TUI is.

[`nimbus-cli`](https://github.com/PeachGB/nimbus/tree/main/crates/cli) is the smallest of the existing frontends and the best one to read first —
it's close to a direct mapping from a parsed command to an `App` method. [`nimbus-tui`](https://github.com/PeachGB/nimbus/tree/main/crates/tui) shows
the rendering side, including how to drive an embedded [`nimbus-creator`](https://github.com/PeachGB/nimbus/tree/main/crates/creator) wizard from your
own event loop. [`nimbus-gui`](https://github.com/PeachGB/nimbus/tree/main/crates/gui) shows how to drive `App` from
async tasks, using `AppHandle` so listings and previews don't wait behind a running transfer
while the UI thread never waits on a vault.

Issues and pull requests are welcome, and an `App` method that's awkward to drive from outside
a terminal is a bug worth reporting — the whole point of the split is that it shouldn't be.

## What's here

- **`config.rs`** — `CliConfig`: the on-disk shape read from `<config>/.nimbus/cli_config.toml`
  (`default_local_vault`, defaulting to `true`; `local_vault_path`, defaulting to `$HOME`). The
  directory comes from `nimbus_vault::config_home()` rather than being rebuilt here, so the CLI
  config and the vault configs written by [`nimbus-creator`](https://github.com/PeachGB/nimbus/tree/main/crates/creator) can't drift apart.
  `CliConfig::load()` returns the default config if the file doesn't exist yet, rather than
  erroring.
- **`app.rs`** — `App`: holds every registered `Vault` (by name), the special `LOCAL` vault (the
  user's own filesystem, when `default_local_vault` is enabled), the current vault/cwd, and
  vault-config paths so they can be re-registered on the next run. `App::init()` loads
  `CliConfig` (a relative `local_vault_path` resolves against `cli_config.toml`'s directory), opens the vaults registered in `<state>/nimbus/session.toml` (`<state>` is the platform state directory, else its local data directory, never the temp directory; on macOS and Windows only, a session file an older version left in the temp directory is moved over once. On macOS only if it is a regular file the user owns that no one else can write, in a directory that is the same (anything else is left alone with a warning); Windows's temp directory is per-user), and (re-)registers
  `LOCAL` from `CliConfig` only if the registry didn't already open a `LOCAL` config; a saved
  custom `LOCAL` keeps its own root. `App::save()` writes that session file back.

  The session path is a **field** (`state_path`), not a constant, so tests can point it at a
  scratch file. That isn't stylistic: `save()` used to write the real session file
  unconditionally, so `cargo test` rewrote the developer's own vault registry.

  **`app/shared.rs`** — `AppHandle`, a cheap clone of `App`'s opened vaults and local-vault
  roots with no session position: see [AppHandle and concurrent browsing](#apphandle-and-concurrent-browsing).
  Each opened vault carries a `RegistrationId` from a monotonic counter; `bind` captures a
  `VaultRef`, and `vault_bound` resolves it only while that registration is still current.
  The `LOCAL` registration also stores its effective canonical filesystem root: the origin's
  local root combined with the outer vault's root id, validated with the origin's path and
  containment rules when inserted and replaced or removed atomically with the registration, so
  `put`/`get` and `local_vault_directory` always use the root of the same registration they
  resolve. A rootless or unresolvable `LOCAL` keeps the precise reason (`has no local folder
  root`, or the underlying validation/canonicalisation error) instead of hiding it.
  `is_stale_registration` recognizes the refusal error and `stale_registration_name` returns the
  stale vault's exact name without parsing its Display text. `App::with_vaults` builds an unsaved
  session from already-opened vaults (for embedders and tests with a custom origin), and
  `App::state_path()` exposes the session file path.

  **`app/jobs.rs`** — the `App::plan_*` methods that resolve `put`/`get`/`mkdir`/`touch`/`rename`/
  `delete`/`cp`/`mv`/`push`/`pull` against the session into a `queue::JobOperation`, binding
  every endpoint vault (and `LOCAL` for `put`/`get`/`push`/`pull`) at plan time, plus
  `plan_confirmed_delete` (which records the user-confirmed kind and forces recursively only for
  a folder) and `plan_cp_from`/`plan_mv_from` for a source already bound by a frontend, and the
  `AppHandle` execution those plans (and `App`'s own command methods) share.

  **`app/snapshot.rs`** — `Snapshot`, the source tree listed before a copy, and `remove_copied`,
  which removes only the snapshot's unchanged files and empty folders after a move's copy. Each
  child leaf is read fresh with `get` and combined with the listing (`Object::refreshed`) right
  before it is placed, and the refreshed object replaces the listing in the snapshot; a folder
  copy therefore costs one extra `get` per child file. An edit made after the folder was listed
  but before the file's turn is copied with its fresh bytes and metadata and its source is
  removed, while files added after the listing or changed after their own refresh are kept and
  reported as a partial completion. A listed file that became a folder fails the copy naming its path before anything
  is placed for it, and the partial destination is cleaned up. A snapshot entry flagged as a
  symbolic link (`META_SYMLINK`) is removed as just the link without recursing into its target.
  A failed source delete keeps the complete copy and says the original could not be fully
  removed; a file left at a removed folder's name on S3 is kept and reported as not copied.
- **`queue.rs`** — a bounded, FIFO background job queue over `JobOperation`s: one job runs at a
  time as a `tokio` task on an `AppHandle`, capturing session paths when planned so later
  navigation can't retarget it. Each vault endpoint is captured as a `VaultRef` bound to the
  registration that was open when it was planned; if that vault is forgotten and another is
  registered under the same name (or `LOCAL` is replaced), the job fails with the plain
  stale-registration error and nothing is changed on either vault. Reports aggregated `JobProgress` (totals, current file, files/
  bytes done, fraction, graceful without sizes) and lifecycle events over a bounded channel
  (progress is coalesced/throttled and best-effort; finished events are awaited, and a queued
  cancel waits for room rather than losing its `Finished`), supports cooperative cancellation
  with `CancelToken`, and keeps bounded waiting/history lists (`MAX_QUEUED_JOBS`,
  `MAX_FINISHED_JOBS`, `EVENT_CHANNEL_CAPACITY`). `submit_batch` stops at the first failure; a
  move cancelled during its copy leaves its source intact and queues behind it carry on. File
  transfers cancel between files, per stream chunk and after the final chunk before
  success/source removal; once a move starts removing the copied source it finishes that walk
  instead of stopping halfway. `push`/`pull` check the token after taking the write gate, so a
  sync cancelled while waiting doesn't start, but `Vault`'s sync API has no mid-sync
  progress/cancellation hook.
- **`session_manager.rs`** — `SessionManager` and `UserSession`: the server-side mapping from
  an authenticated identity to its own single-user `App`, with its own `state_path`
  (`<users-root>/<identity>/session.toml`), its own `LOCAL` root
  (`<users-root>/<identity>/local`, never the server process's `$HOME`), and its own
  asynchronous lock so two identities never block each other. `validate_identity` enforces a
  conservative safe directory-name rule (ASCII letters, digits, `-`, `_`, `.`; starts with an
  alphanumeric; no trailing `.`; 1–64 bytes; not a Windows device name); invalid names are
  rejected, never encoded. Identity names are compared case-sensitively, but names that differ
  only in ASCII case are refused as colliding duplicates (`identity_collision_key`), including
  against existing `<users-root>/<identity>/` directories, so `Alice` and `alice` can never
  share a directory on a case-insensitive filesystem and behavior is identical on Linux, Windows
  and macOS. See [A server with several users](#a-server-with-several-users).
- **`progress.rs`** — `Progress`, `TransferEvent`, `CancelToken` and `Cancelled` (re-exported at
  the crate root): a cheap, thread-safe callback that `upload`/`download` and the other
  transfers call with one `Total` event first (file count, and combined size unless some file's
  size is unknown), then a `File` event as each file starts (its path relative to the transfer's
  top object's parent, and its size if known) and a `Bytes` event for every chunk as it streams
  through. `Progress::with_cancel` attaches a cooperative token checked between files and for
  every stream chunk; cancellation returns `Cancelled` through the ordinary error path so
  partial-copy cleanup runs and a move cancelled before removal keeps its source. Once source
  removal after a completed copy starts, cancellation is no longer checked.
- **`opener.rs`** — handing a fetched copy of an object to something outside nimbus:
  `is_executable` (sniffs content, since a vault carries no permission bits), `run_executable`,
  `try_os_open` (the OS's file-association handler; on Windows it calls `ShellExecuteW`
  directly with the `open` verb so shell metacharacters in a name are never parsed),
  `editor_command` (`$EDITOR`/`$VISUAL`, else a platform default), and
  `private_scratch_dir(prefix)`, the private temp directory the copies go in (`0700` on
  Unix). On Windows a `.bat`/`.cmd` is run through `cmd.exe` with its path double-quoted and
  each `%` escaped, so `&`, `|` and `%` in a name are never parsed as shell syntax. A fetched
  copy keeps the object's own name, so on Windows an object whose name contains a reserved
  character such as `|` cannot be copied to a temp file or opened. Launching a process isn't
  terminal code; a frontend that runs in a terminal releases it before calling these, and the
  TUI keeps its own "press any key" pause.

## The session file

`SavedState` holds three things: `vault_configs` (the `name → config path` registry),
`current_vault`, and `cwd_path`. The last two are what let a one-shot `nimbus-cli ls` pick up
where the previous `nimbus-cli cd docs` left off. Both are `#[serde(default)]`, so session files
written before they existed still load.

Restoring the directory can't happen in `init()`: turning a path back into an `ObjectId` means
walking it with one `Vault::find` per component, which is `async` and reaches the origin, and
`init()` is a sync constructor. So `init()` parks what it read in a private field and
**`App::restore_session()`** (async) applies it. Frontends that want the behaviour call it right
after `init()`; ones that don't (the TUI opens on its own vault picker) simply don't.

Two rules protect the session from being destroyed by a transient failure:

- A vault whose config **doesn't build right now** is warned about and skipped for the session,
  but stays in the registry. Config building can fail for reasons that aren't permanent — an
  `[origin_config.auth]` whose `token_env` isn't exported in this shell — and dropping the entry
  would have the next `save()` unregister the vault for good. `open_vaults` therefore borrows
  the registry instead of consuming it, and `forget_vault` checks the *registry*, so a vault that
  can't be opened can still be unregistered.
- `save()` leaves a session that was read but never restored (a frontend that skips
  `restore_session`) exactly as it found it, rather than overwriting it with the root. Otherwise
  opening the TUI would wipe the CLI's position.

`restore_session` degrades rather than failing: a vault that's gone leaves you at the app root, a
directory that's gone leaves you at that vault's root (`select` has already put you there), each
with a warning on stderr.

## A server with several users

`SessionManager::new(users_root)` maps identities (typically from the daemon's `[auth]` layer)
to `Arc<UserSession>`. `SessionManager::session(identity, vault_configs)` validates the
identity, creates `<users_root>/<identity>/` on first use (`0700` on Unix, like the
`<identity>/local` directory below), and builds that user's `App` with:

- its own session file, `<users_root>/<identity>/session.toml`;
- its own `LOCAL` vault rooted at `<users_root>/<identity>/local` — never the server process's
  `$HOME`, and never affected by the process's `cli_config.toml`;
- only the vault config paths in `vault_configs`, plus its private `LOCAL`.

The grants passed on the first call for an identity are fixed for that session; later calls for
the same spelling return the same `Arc<UserSession>` (and its position). To change what an
identity may see, create a new manager (in practice, restart the server). Unknown or invalid
identity names are errors (`validate_identity`), so `../alice` or `a/b` never reaches a path
join. A spelling that differs only in case from an open identity or an existing directory under
the users root is also an error — before any directory is created — so two identities never
share a case-insensitive filesystem directory. Each missing directory is created with mode
`0700` by the `mkdir` itself; an existing session directory is still hardened to `0700` through a
no-follow directory handle on Linux and macOS (using platform-specific flags, so it is also
correct on aarch64, arm and powerpc; a symlink there is refused), or a symlink metadata check
before opening on other Unix targets. The special `anonymous` and
`bearer` names are accepted as they are, with no new reserved names. Each `UserSession` has its
own `tokio::sync::Mutex<App>` (`UserSession::lock` /
`with_app`), so two identities' calls never block each other; calls for one identity serialise
on that user's lock. `UserSession::handle()` returns an `AppHandle` for reads that should not
take even that lock.

Per-user vault access is part of the contract: a session opens only the vaults it was granted.
A server that only serves `Vault`s (like `nimbus-daemon`, whose HTTP API has no `App` or cwd)
enforces the same rule in its own request layer — a table of identity → granted vault names,
an index filtered to those names, and a plain `403` for an ungranted vault — and keeps
operator-defined scheduled jobs on an unrestricted handle. The daemon's `[access]` config and
its startup validation (unknown identity, unsafe or case-colliding identity name, unknown
vault) live in
[`crates/daemon/README.md`](https://github.com/PeachGB/nimbus/blob/main/crates/daemon/README.md#access-and-named-identities).

## Commands exposed by `App`

`ls`, `vaults`, `select`, `new_vault`, `forget_vault`, `cd` (plus `cd_completions`, used by
`nimbus-cli`'s tab completion), `put`, `get`, `mkdir`, `touch`, `rename`, `cp`, `mv`, `delete`,
`push`, `pull`, `exit`. See [`crates/cli/README.md`](https://github.com/PeachGB/nimbus/blob/main/crates/cli/README.md) for the user-facing
command reference these map to. `restore_session` sits alongside them but isn't a user command —
it's the async half of `init`, described above.

`exit` is the odd one out: it `save()`s and then calls `std::process::exit(0)` itself, rather
than reporting back that the frontend should shut down. `nimbus-tui` therefore never routes its
own quit through it — it has an event loop and a terminal to restore first.

Alongside those are data-returning methods, for frontends that render rather than print:
`vault_names()`, `local_vault_name()` (the fixed local side of `push`/`pull`), `list_cwd()`,
`list_at(vault, dir)`, `fetch_object_bytes(id)` and
`write_object_bytes(id, bytes)`. The last two are what let the TUI open a file in an editor and
save the result back. `fresh_object`, `write_object_bytes` and `save_edit` each have an `_in`
variant taking the vault by name, for a file opened from a vault the user has since navigated
away from; the plain ones use the current vault.

`upload(local, vault, dest_dir, name, force, progress)` and
`download(vault, source, dest_dir, name, force, progress)` copy a file or a whole directory
between any absolute local path and a vault directory, optionally under a new name, reporting to
an optional `Progress`; `upload` returns the top-level object it wrote. They follow the same
collision and clean-up rules as `cp`, but unlike
`put`/`get` they are **not** bounded by `LOCAL`'s root and don't need `LOCAL` at all: they're for
a path the user picked in a frontend's file picker or dragged from a file manager, which can be
on any drive. Each builds a throwaway fs vault over the local side and copies with the same
`deep_copy` as every other transfer. For an uploaded directory that vault is rooted at the
directory itself (resolved to its real path), so the fs origin's containment check applies
to everything inside it: a symlink in it that leads out of it (`notes -> ../secret.txt`,
`keys -> ~/.ssh`, `up -> ..`) is never read, and the upload fails and removes what it wrote
instead of sending what the link points at. Links that stay inside are followed. A single file
has nothing inside to follow, so its vault is rooted at the directory holding it. A chosen path
that is itself a symlink is resolved first and lands under the link's own name.

- `put`/`get`/`cp`/`mv` all follow the same pattern: resolve the source path to an `ObjectId` via
  `Vault::find`, `get` its `Object`, `put` it under the resolved destination, and — for `Leaf`s
  only — `fetch` the payload from the source and `send` it to whatever `Object` `put` returned
  (not the pre-`put` object; see
  [`crates/vault/README.md`](https://github.com/PeachGB/nimbus/blob/main/crates/vault/README.md#the-put-contract)).
- `put`/`get` additionally resolve local-filesystem paths through `resolve_local_path_in`,
  which canonicalizes the input and rejects anything outside the effective canonical root stored
  on the same `LOCAL` registration they bind — the origin root plus the outer vault's root id,
  validated by the origin's own path/containment rules. This is the boundary that keeps `LOCAL`
  from touching files outside its root when a path is typed (`upload`/`download` take a path the
  user picked instead, and aren't bounded by it). Replacing `LOCAL` moves that root with its
  registration, including a startup `LOCAL` config saved in the registry, so an old-root path is
  rejected and a new-root path resolves against the replacement. `get` with **no** destination
  targets the local vault's root and only needs the `LOCAL` binding, so a non-filesystem `LOCAL`
  still supports that default; an explicit destination needs a local folder root. `put` always
  needs one.
- `cd` with no vault selected treats the path's first component as a vault name (`select`s it)
  and recurses on the remainder; with a vault selected, it resolves the path relative to the
  current directory via `Vault::find`.

### File manager and vault creation APIs

`transfer_to` accepts an absolute source path and a destination vault, parent and
final name. A same-named directory that appears between planning and execution is
a clash. Replacement accepts only a file over a file. CLI `cp` and `mv` also accept
an existing directory as a shorthand destination. Transfers between local vault configurations
that alias one filesystem tree (including through symlinks, or a case- or Unicode-normalisation-
only difference on a case-insensitive filesystem) or between S3 vaults scoped to overlapping key
prefixes of one bucket refuse a destination that is the source itself, lies inside it, or is an
ancestor of it, so a move cannot copy into the source tree and then delete the copy; the local
guard compares physical entry identity without following a final symlink (distinct hard links
still count as different entries), and the storage guard compares the backing bucket identity
and segment-aware full keys (so `docs` and `docs2` are disjoint). This applies to copies and
moves through `transfer_to`, direct `cp`/`mv`, and queued operations.

A move between vaults, or on an origin without native rename, copies from a snapshot first and
then removes only what that snapshot copied. Immediately before each child leaf is placed, it is
read fresh with `get` and combined with the listing (`Object::refreshed`), storing the refreshed
object in the snapshot; a folder copy costs one extra `get` per child file (the top-level object is
already read fresh and branches are not refreshed). An edit made after the folder was listed but
before the file's turn is therefore copied with its fresh bytes and metadata and its source is
removed. A listed file that became a folder fails the copy naming its path before it is placed.
Each leaf is read fresh again and deleted only when its size, modification time and (when both
sides expose one) content hash still match the copied snapshot and its kind and name are
unchanged; a branch is deleted only when its fresh listing is empty.
If the listing says the branch is gone, a fresh read checks that nothing is left at its name: a
file there (the other side of an ambiguous S3 name, once the folder side is removed) is kept and
reported as not copied. Files added to the source after the listing, or edited after their own refresh, are kept there, and
the move returns an error saying the copy succeeded but the original was only partly removed,
naming the kept items. If removing a copied source item fails, the complete copy is kept and the
error says the original could not be fully removed: a failure such as a timeout can arrive after
the origin really deleted the source, so the copy may be the only one left.
Edits can only be detected through the size, modified time or content hash the origin's
`get`/`list` report: on an origin that carries none of those, an edit made during the move can't
be seen and the unchanged-looking file is removed from the source. A snapshot entry flagged as a
symbolic link (by `OriginFileSystem`, through `META_SYMLINK`) is removed as a unit as just the
link after a fresh check that it is still a link, without recursing into the folder it points at
even when the copy followed that in-root link; the link's target is never deleted. A link replaced
by a regular entry during the move is kept and reported as changed. A rename's copy fallback does
the same and reports the kept items under the old name. The walk doesn't check cancellation
partway, so a cancel before removal keeps the whole source and removes a new destination, while a
cancel after removal starts lets the walk finish. There is no conditional delete primitive in
`Origin`, so an external writer acting between the fresh check and a delete is still a narrow
race; nimbus's own writes are serialised by the write gate and cannot interleave.

`read_file_at_most` reads a file's bytes without changing the current vault or folder.
The byte limit is enforced against the stream even when the origin's size metadata
is missing or out of date.

`local_vault_directory(path)` maps a folder on this computer to its vault-absolute path
inside `LOCAL`, rejecting missing paths, non-folders and anything that resolves outside
the current `LOCAL` registration's root (symlinks included). Replacing or clearing `LOCAL`
changes or removes that root with the registration. `nimbus-gui` calls it for
`nimbus-gui <folder>` and for its desktop entry's `MimeType=inode/directory;` launches.

`App::create_vault` checks names, prepares storage and saves a new config before
registering it, validating the draft before dropping a previous unfinished attempt's
bookkeeping so a failed alternative name (bad name, duplicate, unconfirmed backup, invalid
storage) still leaves the original retained key retryable. A failed key write removes the
managed storage folder it just created and unlocks the form without touching an existing key
file. An existing key file is reused only when its parsed key matches the confirmed backup
byte-for-byte (compared in constant time); a different key file is refused rather than silently
used, and is never overwritten or removed. A failed config save also removes that storage; a key
file this attempt wrote is kept for retry (the error names its path, and retrying the same
draft reuses it instead of writing a new key), while changing the name starts a fresh draft and
leaves the old key file on disk. An unencrypted draft drops stale key bookkeeping while keeping
the old key file recoverable. A config that can't be opened removes only files this attempt
wrote (a reused pre-existing key is kept) and unlocks the form; once a config is saved and
opens, keep the returned saved paths with the form when retrying registration after a partial
failure. `App::register_vault`
accepts an existing config and returns its name; `App::register_vault_outcome` (and
`App::create_vault_outcome`) return a `VaultRegistration` with the name and whether an existing
registration was replaced. Reloading a vault already open under the same name — including
re-registering the same config path — issues a fresh registration id and clears the session's
focused vault/folder and remembered position for that name, restoring them if saving the
registry fails. `App::forget_vault` removes its registry entry. The
`vault_creation` module supplies origin field definitions (`fs`, `http`, `s3`, `command`,
`vault`), config construction, and key backup and exclusive key creation for both creation
wizards.

## AppHandle and concurrent browsing

`App::handle()` returns a cloneable `AppHandle` over the same opened vaults and local-vault
roots, without the session's position. Methods that don't depend on `current_vault`/`cwd_path`
live on it: `vault_names`, `has_vault`, `bind`, `list_at`, `read_file_at_most`, `fresh_object_in`,
`save_edit_in`, `write_object_bytes_in`, `upload`, `download`, `transfer_to`, `transfer_paths`,
`put_resolved`, `get_resolved`, `mkdir`, `touch`, `delete`, `rename`, `rename_with_progress`,
`delete_with_progress`, `delete_confirmed`, `mkdir_with_progress`, `touch_with_progress`,
`push_vault_with`, `pull_vault_with`, `push_vault_with_progress`, `pull_vault_with_progress`,
`lock_writes` and `local_vault_directory`. Methods that name vault endpoints take `&VaultRef` bindings rather than
bare names; `App`'s own methods keep the name-based signatures and bind internally, so CLI, TUI,
GUI and embedders share one implementation. Every mutating call takes the write gate first, then
resolves all of its bindings (including `LOCAL` for `put`/`get`/`push`/`pull`) and uses those
vaults for the whole operation. If a vault was forgotten or replaced after the binding was
captured, it refuses with `vault '<name>' was forgotten or replaced after this was planned —
nothing was changed` (recognized by `is_stale_registration`; `stale_registration_name` extracts
the name without parsing the message) before touching any vault.
`push_vault_with_progress` and `pull_vault_with_progress` resolve the peer and `LOCAL` bindings
under the gate, so a forgotten and re-added name cannot redirect a sync at the new origin.
`lock_writes` waits for in-flight writes and holds the gate while its guard
exists, which is what the GUI's close flow uses to let a running transfer or sync finish (or
report the vault busy) instead of exiting mid-write.

`App::plan_put`, `plan_get`, `plan_mkdir`, `plan_touch`, `plan_rename`, `plan_delete`, `plan_cp`,
`plan_mv`, `plan_confirmed_delete`, `plan_cp_from`, `plan_mv_from`, `plan_push` and `plan_pull`
resolve a command's arguments against the session now and return a `queue::JobOperation` that can run later, with
every vault endpoint bound to its current registration (including `LOCAL` for
`put`/`get`/`push`/`pull`). `plan_cp_from`/`plan_mv_from` take an already-bound source vault and
an absolute source path (a frontend's clipboard) and resolve only the destination spec now; they
check the source binding first, so a vault forgotten or replaced under the same name after the
source was bound is refused at plan time with the stale-registration error rather than acting on
the replacement. For `put`/`get`, the
local-side path is resolved against the effective canonical root (origin root plus outer vault
root id) stored on the exact `LOCAL` registration being bound in the same read; replacing
`LOCAL` moves the root with the registration, so an old-root path is refused as outside the local
vault and a new-root path works. Forgetting and re-registering a vault under the same name before
the job runs therefore makes it fail as stale rather than acting on the replacement; a plan made
after re-registration binds the new vault (and its root for `LOCAL`) and runs normally. `App`'s
blocking command methods plan and execute in one step through the handle; a `queue::JobQueue`
runs the same resolved operations one at a time in the background, reporting progress and
lifecycle events and cancelling through a token checked by the transfer loops.

Reads are lock-free with respect to other reads and writes: a browser tab can list, navigate,
preview or refresh while a transfer step is in flight. Writes on a handle (edits, uploads,
downloads, copies/moves, deletes, renames, syncs) are serialised per user behind the write gate
shared by the `App` and every handle it made; a second write waits for the first, but reads
never wait for either. `save_edit_in`, `write_object_bytes_in` and `upload` return the object as
it is after the write, read back while that gate is still held, so a baseline can't pick up a
concurrent writer's version. Registry changes (`new_vault`, `register_vault`, `forget_vault`,
`create_vault`), `select`/`cd` and `save` stay on `App`'s own lock and are visible through every
`AppHandle` because they share the same opened-vault map. `nimbus-gui` keeps its positional
calls on the session lock and runs listings, previews, edit checks and transfer steps through
`AppHandle`.

## Path specs

`resolve_spec` is how nearly every command turns a typed argument into a `(vault, absolute path)`
pair:

| Spec | Resolves to |
|------|-------------|
| `notes.txt` | relative to `cwd_path`, in the current (or explicitly named) vault |
| `/docs/notes.txt` | absolute within that vault |
| `backup:/inbox` | the vault named `backup`, from **its** root |

`split_vault_spec` only treats a `name:` prefix as a vault when `name` is actually registered, so
an object whose name contains a colon still resolves as a path. A qualified spec resolves from
that vault's root because there is no meaningful "current directory" in a vault you aren't
standing in.

## Recursion, renaming, and the guards

- **`deep_copy`** is what makes `cp`/`mv`/`rename`/`upload`/`download` work on directories.
  `Vault::put` on a `Branch` only creates the entry itself — it knows nothing about children — so
  without recursion a moved directory would arrive empty and the source would then be removed.
  It takes an optional `rename_to`, which applies to the **top level only**; descendants keep
  their own names, and an optional `Progress` it reports each file and its bytes to.
  It copies from a **snapshot**: `copy_or_clean_up` lists the whole source tree before writing
  anything, so a copy whose destination lies inside its source copies only what was there at
  the start instead of walking into its own copy. The into-itself guard below can't catch that
  between two vaults over the same files, such as an `upload` from a folder into a vault rooted
  around it. Before placing each child leaf, `deep_copy` reads it fresh with `get` and combines
  it with the listing (`Object::refreshed`), storing the refreshed object back in the snapshot:
  a folder copy costs one extra `get` per child file on the source (the top-level object is
  already read fresh and branches are not refreshed), an edit made after the folder was listed is
  copied with its fresh metadata, and a listed file that became a folder fails naming its path
  before it is placed. A move hands that same snapshot to `remove_copied`, so only the copied
  items are removed from the source; anything added after the listing or changed after its own
  refresh is kept and reported. Removal also costs one `get` per file and one `list` per folder on a remote
  origin, beyond the copy. Copying still follows an in-root directory link, but removal deletes
  such a link as a link and never walks into its target.
- **`rename`** re-checks the live destination listing, then tries `Vault::rename_no_replace`.
  Filesystem origins on Linux, Windows and macOS use a native move that refuses an existing
  target in the same operation. Origins without this capability use their existing native
  rename, or copy and then remove only the copied snapshot items if they have no native rename;
  the copy refreshes each child leaf with one extra `get` per file first, so an edit after
  listing is copied with fresh metadata and its source removed, while items added after the
  listing or changed after their own refresh are kept under the old name and reported as partial
  completion. A failed source removal keeps the complete renamed copy in place and
  reports that the original could not be fully removed. Moving or renaming an ambiguous S3 name
  copies only the folder side and reports the file kept under the old name. Those paths still have a
  concurrent-writer race after the live check.
- **`mv` within one vault** uses `Vault::rename_no_replace` when replacement isn't allowed
  (falling back to `Vault::rename` only for origins that lack no-replace), or `Vault::rename`
  when replacing; on `VaultError::Unsupported` it falls back to copying and then removing only
  the copied snapshot items. The no-replace native move avoids overwriting a destination a
  concurrent writer created after the placement check; origins without it keep the documented
  live-check race. The copy fallback used by both commands refreshes each child leaf before
  placing it (one extra `get` per file), cleans up partial copies when the copy fails, keeps the
  complete copy when a source delete fails and says the original could not be fully removed, and
  reports items that changed after that refresh instead of deleting them.
- **`cp`/`mv`/`put`/`get` destinations** may be an existing directory (the object keeps its
  name) or a path that doesn't exist yet (it lands in its parent under that new name). Replacing
  an existing object needs the `*_with(.., force: true)` variants (`check_placement`), and a
  file never replaces a directory or vice versa, even forced.
- **`push`/`pull`** return the vault's `SyncReport` (re-exported as `nimbus_core::SyncReport`),
  and `push_with`/`pull_with` take `force`. Files newer at the destination are reported as
  conflicts instead of overwritten. When both origins expose `Metadata::content_hash`, equal
  content hashes are unchanged even with different mtimes, while unequal hashes fall back to
  the mtime rules so a content change preserving size and mtime is still copied or conflicted.
- **Saving an edit** (`fresh_object` before opening, `save_edit` after) refuses with
  `SaveOutcome::ChangedMeanwhile` when the object changed in between, instead of overwriting
  that change; the check includes the optional content hash when the origin offers one, and
  reads through a nested `type = "vault"` origin reach its backing storage rather than the
  inner vault's cache, so an edit made after a listing is still caught. New
  content writes clear the old `modified` time and `content_hash` before `send`, so a stale
  hash never masks the edit and the destination origin records/computes the new hash.
- **Session state** is written with `fsutil::atomic_write` (mode `0600`) and *merged*. Each save
  applies only the vaults this session registered or forgot to the registry currently on disk,
  so concurrent sessions don't undo each other. An unparseable state file is moved to `.bak` at
  startup instead of failing every command.
- The **into-itself guard** rejects any destination whose path starts with the source's, with no
  exemption for the two being equal — pasting a directory into itself resolves to exactly that.
  A move there can't work, and a copy (which terminates, thanks to the snapshot) would nest the
  tree inside itself, which is almost never what was meant. `starts_with` is component-wise, so
  `cp a.txt a.txt.bak` and `cp docs docs2` are unaffected.
- **`delete`** refuses a non-empty directory unless forced. The check only runs for directories:
  asking an origin to list a leaf is an error, not an empty listing, so applying it universally
  made every file undeletable without `--force`. `delete_confirmed` (used by the GUI and TUI
  delete confirmations) also records the `ConfirmedKind` the user saw and refuses under the
  write gate if the path is now the other kind: a file replaced by a non-empty folder is left
  intact with a plain error, while a folder confirmed as a folder still deletes with its
  contents. The kind and `force` stay independent on a `JobOperation::Delete`: only `force`
  makes a delete recursive, so an expected folder without `force` still refuses a non-empty one.
- **`new_vault`** canonicalizes the config path first, so the session stores an absolute path that
  opens from any directory, and two spellings of one file count as the same config. It refuses a
  name already registered to a *different* config path — silently
  replacing the entry would leave the original vault unreachable, with nothing pointing at its
  data. Re-registering the **same** path is allowed, and is how an edit to a config file gets
  picked up (including fixing one that failed to open). A reload replaces the open registration:
  it issues a fresh registration id, reports `replaced: true` from
  `register_vault_outcome`/`create_vault_outcome`, and clears the focused session position and
  remembered session entry for that name so the next navigation binds the updated root; a failed
  registry save restores the old position and registration. Frontends use the outcome to retire
  state bound to the old registration. `forget_vault` frees a name; it is
  registry bookkeeping only and never touches the vault's config file or the data in its origin.
  Every insertion under a name (including forgetting then re-registering, reloading the same
  config path, or replacing `LOCAL`) issues a new registration id, so bindings captured against
  the earlier registration are refused as stale. For `LOCAL`, its canonical root is stored with
  that registration and replaced or removed with it.

## License

Licensed under either of [Apache License, Version 2.0](https://github.com/PeachGB/nimbus/blob/main/crates/core/LICENSE-APACHE) or
[MIT license](https://github.com/PeachGB/nimbus/blob/main/crates/core/LICENSE-MIT) at your option — the same terms as the rest of the workspace.
