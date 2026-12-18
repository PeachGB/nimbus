# Nimbus

Nimbus is a generic sync abstraction: a tree of objects (a **vault**) whose actual
storage lives behind a pluggable **origin** — a local directory, an HTTP API, an
S3-compatible bucket, an arbitrary shell command, or another vault. Syncing "a folder
on disk" and "objects behind a REST API" or an S3 bucket run through the exact same
code path, because all are just implementations of one `Origin` trait.

The quickest way to see what that means is the file manager:

```bash
cargo install nimbus-tui && nimbus-tui
```

![nimbus-tui's vault list](https://raw.githubusercontent.com/PeachGB/nimbus/main/pictures/nimbus-tui-vaults.png)

Every vault in that list is a different backend — a local directory, a
[`nimbus-daemon`](crates/daemon/README.md) over HTTP, an S3-compatible bucket, a shell script, a
vault wrapping another vault. Open one and the backend stops being visible:

![browsing cmd-vault, a vault backed by shell commands](https://raw.githubusercontent.com/PeachGB/nimbus/main/pictures/nimbus-tui-cmd-vault.png)

That's `cmd-vault`, whose every operation is a shell command named in a TOML file —
a POSIX script for `list`/`get`, a plain `cat` to read an object, an `rm` to delete
one. It still browses as a tree with sizes and modified times, and the same keys
move things around inside it.

![browsing LOCAL, with README.txt on the clipboard](https://raw.githubusercontent.com/PeachGB/nimbus/main/pictures/nimbus-tui-local.png)

And that's `LOCAL` — your own filesystem, registered by default and rooted at
`$HOME`, so a fresh install is already a working terminal file manager with no
vaults configured at all. The `[copy: README.txt]` in the corner is the clipboard:
yank in one vault, walk to another, paste, and the transfer between two unrelated
origins is the same three keys it would be inside one directory.

Rather use a mouse? [`nimbus-gui`](crates/gui/README.md) browses and edits the same vaults.
Split two folders side by side to move files between tabs, or rearrange the panels to suit your screen.

> New in 0.4.0 (unreleased). Until then, build from a checkout: `cargo install --path crates/gui`

## Install

Install the terminal tools you use from [crates.io](https://crates.io/search?q=nimbus).
Build the desktop app from a checkout with Rust 1.100 or newer.

```bash
cargo install nimbus-tui       # the file manager — start here
cargo install nimbus-cli       # the REPL / one-shot command
cargo install nimbus-daemon    # the HTTP server
cargo install nimbus-creator   # the vault wizard on its own
```

To install the desktop app from the workspace, run

```sh
cargo +1.100.1 install --path crates/gui --locked
```

On Linux the GUI also needs `pkg-config` and the fontconfig, FreeType and XKB development
packages; see the [GUI guide](crates/gui/README.md#building-and-testing) for the package
names and the macOS and Windows notes.

On Linux, `packaging/linux/build.sh` builds an installable `.deb` and a portable AppImage for
`nimbus-gui` with Rust 1.100.1. It needs the GUI build packages above plus `ar`, `tar`, `xz`,
`readelf`, `md5sum`, `sha256sum`, `file`, `paste`, `du`, `cmp`, `desktop-file-validate`, and
`curl` for the AppImage tooling, which is downloaded once, pinned by checksum, into
`~/.cache/nimbus-packaging`. Artifacts are written to `dist/linux/`:

```sh
packaging/linux/build.sh
sudo apt install ./dist/linux/nimbus-gui_*_amd64.deb   # or: sudo dpkg -i <file> && sudo apt -f install
./dist/linux/nimbus-gui-*-x86_64.AppImage               # needs FUSE 2; add --appimage-extract-and-run without it
```

Installing the `.deb` places `/usr/bin/nimbus-gui`, its desktop entry and icon in the system
application menu, and the licence in `/usr/share/doc/nimbus-gui/`. The packages are unsigned;
the AppImage uses the desktop's X11/XKB libraries and system Vulkan or GL stack. Running the
AppImage normally needs FUSE 2 (`libfuse2` and `fusermount` on Debian/Ubuntu); without FUSE,
add `--appimage-extract-and-run` (or set `APPIMAGE_EXTRACT_AND_RUN=1`) to run it anyway. See
the [GUI guide](crates/gui/README.md#linux-packages) for build options and limitations.

> New in 0.4.0 (unreleased). Until then, build the Windows package from a checkout: `packaging/windows/build.ps1`

On Windows, `packaging\windows\build.ps1` builds an unsigned x64 `.msi` installer for
`nimbus-gui` with Rust 1.100.1, PowerShell and the Windows SDK (`fxc.exe`). The first build
downloads the pinned WiX Toolset 3.14.1 (MS-RL, build-time only) into
`%NIMBUS_PACKAGING_CACHE%` or `%LOCALAPPDATA%\nimbus-packaging` and verifies its SHA-256.
Artifacts are written to `dist/windows/`:

```powershell
.\packaging\windows\build.ps1
msiexec /i .\dist\windows\nimbus-gui-<version>-x64.msi
```

If PowerShell's execution policy blocks local scripts, run the build script with
`powershell -ExecutionPolicy Bypass -File .\packaging\windows\build.ps1` or
`pwsh -ExecutionPolicy Bypass -File .\packaging\windows\build.ps1`.

Installing the `.msi` places `nimbus-gui.exe` and the licence files in `%ProgramFiles%\Nimbus`,
adds a Start Menu shortcut and an Add/Remove Programs entry, and needs administrator rights.
The installer is unsigned, so SmartScreen may warn; see the
[GUI guide](crates/gui/README.md#windows-packages) for options and limitations.

> New in 0.4.0 (unreleased). Until then, build the macOS package from a checkout: `packaging/macos/build.sh`

On macOS, `packaging/macos/build.sh` builds an unsigned `.dmg` disk image for `nimbus-gui`
with Rust 1.100.1; no Xcode Metal toolchain is needed because the workspace enables gpui's
`runtime_shaders` feature. Artifacts are written to `dist/macos/`:

```sh
packaging/macos/build.sh
open ./dist/macos/nimbus-gui-<version>-aarch64.dmg   # x86_64 on Intel Macs
```

Open the disk image and drag `Nimbus` to `Applications` to install it. The disk image is
unsigned, so a downloaded copy is blocked by Gatekeeper until you right-click the app and
choose **Open** (or allow it under System Settings → Privacy & Security), remove the
quarantine with `xattr -dr com.apple.quarantine /Applications/Nimbus.app`, or build it
yourself; see the [GUI guide](crates/gui/README.md#macos-packages) for opening a folder and the
owner's signing steps.

To use the libraries from your own crate:

```bash
cargo add nimbus-vault         # the foundation: the vault/origin model
cargo add nimbus-core          # the app layer on it: registry, session, commands
```

To build the whole workspace from a checkout, including the GUI, run

```bash
cargo +1.100.1 build --workspace --release
```

Build a single crate with `-p`, e.g. `cargo build -p nimbus-vault --release`.
The six crates outside the GUI keep their **Rust 1.88** minimum.

## The crates

This repo is a Cargo workspace with seven crates:

| Crate | Install | What it is |
|-------|---------|------------|
| [`nimbus-tui`](crates/tui/README.md) | `cargo install nimbus-tui` | A ranger-style terminal file manager over vaults, and a usable one over plain `$HOME` with no vaults at all. |
| [`nimbus-gui`](crates/gui/README.md) | `cargo +1.100.1 install --path crates/gui --locked` | A gpui desktop file manager with vault creation, file transfers and a saved docking layout. Requires Rust 1.100. |
| [`nimbus-cli`](crates/cli/README.md) | `cargo install nimbus-cli` | One command per invocation, or an interactive REPL. |
| [`nimbus-daemon`](crates/daemon/README.md) | `cargo install nimbus-daemon` | Serves a directory of vaults over HTTP or HTTPS, for the `http` origin to mount, with optional scheduled `push`/`pull` jobs. |
| [`nimbus-creator`](crates/creator/README.md) | `cargo install nimbus-creator` | An interactive Ratatui wizard that builds a `vault.toml`, embeddable from another frontend. |
| [`nimbus-vault`](crates/vault/README.md) | `cargo add nimbus-vault` | The library everything else is built on: `Object`, `Vault`, `Origin` and its six implementations. |
| [`nimbus-core`](crates/core/README.md) | `cargo add nimbus-core` | The shared core of the frontends above: `App`, holding the vault registry, current vault/cwd, local staging vault, and session persistence. |

The two libraries are two layers, and which one you want depends on how far up you
start. `nimbus-vault` is the foundation: the vault/origin model itself, the only
code that touches a backend, and what every other crate here is built on. A program
that just needs to read and write objects somewhere depends on it and nothing else.

`nimbus-core` is the reusable core of the *applications* built on that model —
everything a nimbus frontend does that isn't drawing to a screen. A registry of
named vaults, which one is selected and where you are inside it, the `vault:path`
spec, one implementation of each command (`cd`, `cp`, `mv`, `push`, `pull`, ...),
and the session that carries all of it between runs. `nimbus-cli`, `nimbus-tui` and
`nimbus-gui` share this application layer and its session file. `App` stays single-user,
as a terminal does; a multi-user server builds one `App` per authenticated identity with
the core `SessionManager` (private state path, private `LOCAL` root, per-identity lock),
and frontends that need to browse while a transfer runs use `AppHandle` for lock-free
reads and serialised writes.

> New in 0.4.0 (unreleased). Until then, build from a checkout with `cargo build --workspace`, or depend on `nimbus-core = { path = "crates/core" }`.

Which is also an invitation: if you want a nimbus frontend that doesn't exist yet —
a web UI, an editor plugin — `nimbus-core` is there to be built on, and that
separation is why it's a published crate rather than an internal module. It owes you
every operation and none of the interface; you owe it an input loop and something
that draws a `Vec<Object>`. See [`crates/core/README.md`](crates/core/README.md).

The CLI and the TUI embed the creator wizard already (`n` in the TUI, `new` with no path
in the CLI), so installing `nimbus-creator` separately is only useful for building a
`vault.toml` without them.

## TUI

`nimbus-tui` is a ranger-style file manager over the same vaults: a list of
registered vaults, and inside each one a browsable object tree with size and
modified-time columns.

```bash
cargo install nimbus-tui   # then: nimbus-tui
cargo run -p nimbus-tui    # or, from a checkout of the workspace
```

Arrow keys or `hjkl` to navigate, `Space` to mark, `y`/`d`/`p` to copy/cut/paste
(navigate to another vault before pasting to cross vaults), `a`/`t`/`c`/`x` to
create a directory, create a file, rename, and delete, `/` to filter, `s`/`S` to
sort, `n` to run the vault-creation wizard, and `?` for the full help overlay
(`c` prompts with the current name pre-filled, so renaming is an edit not a retype).
`:` opens a command line accepting the same commands as `nimbus-cli`.

Pressing `Enter` on a file fetches it, opens it with the OS default handler (or
`$EDITOR`), and writes any edit back to the object's origin on exit. `e` opens it
in `$EDITOR` regardless of what the OS would have picked, and `r` runs it as a
program in the terminal. Long operations run in the background with a progress
bar in the footer; `Esc` cancels the running job while it works. See
[`crates/tui/README.md`](crates/tui/README.md) for the full key reference and the
known limits (one job runs at a time, up to 16 more wait; there's no undo or
trash).

> New in 0.4.0 (unreleased): background jobs with a progress bar and `Esc` cancellation in
> the TUI. Until then, build from a checkout: `cargo run -p nimbus-tui` (or
> `cargo install --path crates/tui`).

## GUI

Open a vault from the Vaults panel and double-click folders to browse. Each browser tab
has its own folder and selection. Use **New** and **Actions** to create, upload, download
or organize files. The clipboard and drag-and-drop work across tabs and vaults, and
files opened in an app save edits back to the vault. On Linux and Windows, right-click
a file and choose **Open With…** to use a different app for that open.

The Details panel previews small text files and images. Transfers & activity shows
progress and errors, and the Sync panel pushes and pulls each registered vault against
the local working vault, asking before overwriting files that are newer at the
destination. Use **New Vault** for a managed vault or a folder you already have. **Advanced…**
configures other origins and encryption, and **Add Existing…** registers a `vault.toml`;
choosing the same config again after editing it reloads that vault under the same name and
clears old cut or copied items and selections from it. **Tools → New Key…** writes a new
encryption key file and **Tools → Decrypt File…** recovers one stored file without a vault.

Drag panel tabs to rearrange the window. The View menu reopens panels and restores the
default layout. **View → Theme** follows the desktop appearance or applies a built-in
or imported palette. The default dark palette uses cool slate surfaces and soft blue
accents inspired by Nord. The GUI remembers the theme, layout and each tab's location. The
focused browser also shares its location with the CLI and TUI through the session file.

```sh
cargo +1.100.1 run -p nimbus-gui
cargo +1.100.1 run -p nimbus-gui -- ~/Documents   # open a folder in the LOCAL vault
```

On Linux you can also install the `.deb` or run the AppImage built by
`packaging/linux/build.sh`; both add the desktop entry and icon, so Nimbus can be opened
from the application menu or on a folder. The AppImage needs FUSE 2 unless run with
`--appimage-extract-and-run`. On Windows, the `.msi` built by `packaging\windows\build.ps1`
installs Nimbus with a Start Menu shortcut; the installer is unsigned. On macOS, the `.dmg`
built by `packaging/macos/build.sh` holds `Nimbus.app` and an `Applications` link; it is
unsigned too. See the [GUI guide](crates/gui/README.md) for shortcuts, vault creation, theme
import and the Linux, Windows and macOS packaging details.

## The model

> New in 0.4.0 (unreleased): content-hash conflict detection — objects may carry an optional SHA-256 `content_hash` and `Object::compare` uses it when both sides have one. Until then, build from a checkout: `cargo build --workspace`.

- **`Object`** — a node in the tree: `Leaf` (has content), `Branch` (has children),
  or `Root`. Objects only carry metadata (name, id, size, content type, modified
  time, an optional SHA-256 `content_hash`, plus a free-form `extra` map) — never raw
  bytes — so listing a tree never materializes its contents into memory.
- **`ObjectId`** — a newtype around `String`, opaque and origin-specific (a relative
  path for the filesystem and S3 origins, an arbitrary id for HTTP/command origins).
- **`Origin`** — the trait every backend implements:

  ```rust
  #[async_trait::async_trait]
  pub trait Origin: Send + Sync {
      async fn fetch(&self, id: &ObjectId) -> VaultResult<ByteStream>;
      async fn list(&self, id: &ObjectId) -> VaultResult<Vec<Object>>;
      async fn get(&self, id: &ObjectId) -> VaultResult<Object>;
      async fn put(&self, object: &mut Object, destination: &ObjectId) -> VaultResult<Object>;
      async fn send(&self, object: &Object, payload: ByteStream) -> VaultResult<()>;
      async fn delete(&self, id: &ObjectId) -> VaultResult<()>;
      // Optional: the default answers `Unsupported`, and callers fall back to copy + delete.
      async fn rename(
          &self,
          id: &ObjectId,
          new_parent: &ObjectId,
          new_name: &str,
      ) -> VaultResult<Object>;
  }
  ```

  `fetch`/`send` are streaming (`ByteStream = BoxStream<'static, VaultResult<Bytes>>`) —
  content moves in chunks, it's never buffered whole into RAM.

  `put(object, destination)` writes `object` under `destination` and returns the
  `Object` as it now exists at the origin. Implementations are allowed, but not
  required, to rename `object` in place (`OriginFileSystem` does, via
  `Object::with_id`; `OriginHTTP`/`OriginCommand`/`OriginS3` don't) — callers should always
  use the *returned* `Object` for anything downstream, never assume `object` was
  mutated. `Vault::put`/`Vault::pull`/`Vault::push` follow this rule and only
  cache on success.

- **`Vault`** — owns one `Origin` plus an in-memory metadata cache
  (`Mutex<HashMap<ObjectId, Object>>`). `get`/`list` populate the cache; `list`
  always re-hits the origin (it's the source of truth) while refreshing the cache.
  `find(path)` resolves a `/`-separated path to an `ObjectId` by walking the tree
  one `list` call per component.

Six built-in origins ship in `nimbus-vault`:

- `OriginFileSystem` (`fs`) — a directory on disk, via `tokio::fs`.
- `OriginHTTP` (`http`) — any REST-ish API, with a `{id}`-templated URL per operation.
- `OriginS3` (`s3`) — an S3-compatible object store (AWS S3, Cloudflare R2, Backblaze B2,
  MinIO): virtual directories via `/` prefixes and a hidden `.nimbus-dir` marker for empty
  directories, modification times kept in `x-amz-meta-nimbus-modified` and content hashes in
  `x-amz-meta-nimbus-content-sha256`, credentials from AWS environment variables or shared
  profiles, streaming multipart uploads. See
  [S3-compatible storage](crates/vault/README.md#s3-compatible-storage-type--s3).
- `OriginCommand` (`command`) — a shell command per operation; the universal escape
  hatch (see below). Commands run under `sh -c`, so on Windows it needs a POSIX `sh` on
  `PATH` (for example from Git Bash).
- `OriginVault` (`vault`) — another `Vault`, wrapped so it can act as an origin
  in its own right (see [Using a vault as an origin](#using-a-vault-as-an-origin)).
- `OriginCrypt` (`crypt`) — another origin's objects encrypted at rest; see
  [Encrypted vaults](crates/vault/README.md#encrypted-vaults-type--crypt).

A vault is fully described by a TOML file, deserialized into `VaultConfig` /
`OriginConfig`:

```toml
# vault.toml — backed by a local directory
name = "my-vault"

[origin_config]
type = "fs"
root = "/srv/data"
```

```toml
# vault.toml — backed by arbitrary shell commands
name = "cmd-vault"

[origin_config]
type = "command"
list_cmd   = "ls"
fetch_cmd  = "cat {id}"
get_cmd    = "stat {id}"
put_cmd    = "touch {id}"
send_cmd   = "touch {id}"
delete_cmd = "rm {id}"
```

```toml
# vault.toml — backed by an HTTP API (e.g. a nimbus-daemon)
name = "remote-vault"

[origin_config]
type = "http"
base_url   = "http://server:8080/v/photos"
list_url   = "/list/{id}"
fetch_url  = "/fetch/{id}"
get_url    = "/get/{id}"
put_url    = "/put/{id}"
send_url   = "/send/{id}"
delete_url = "/delete/{id}"

# optional; omit it and the origin sends no credentials
[origin_config.auth]
type = "bearer"
token_env = "NIMBUS_TOKEN"
```

An HTTPS server (such as a daemon with `[tls]`) takes an `https://` `base_url`, plus an
`[origin_config.tls]` table with `ca_file` or `pin_sha256` when no public CA vouches for its
certificate; see [TLS in `crates/vault/README.md`](crates/vault/README.md#tls-origin_configtls).
A daemon with bearer auth on a network address refuses plain HTTP, so pair
`[origin_config.auth]` with an `https://` `base_url`.

> New in 0.4.0 (unreleased). Until then, clone the repo and build from the checkout: `cargo install --path crates/cli` (or `crates/tui`)

```toml
# vault.toml — backed by an S3-compatible bucket (AWS S3, R2, B2, MinIO)
name = "backup"

[origin_config]
type = "s3"
bucket = "my-bucket"
region = "eu-west-1"             # optional: env, profile, then us-east-1
prefix = "backups/nimbus"        # optional: all keys live under this prefix
endpoint = "https://…"           # optional: R2/MinIO/other; http:// is unencrypted
profile = "work"                 # optional: AWS_PROFILE/AWS_DEFAULT_PROFILE/default

[origin_config.tls]              # optional: same ca_file/pin_sha256 table as http
ca_file = "ca.pem"
```

Credentials come from the supported `AWS_*` environment variables or the shared AWS profile
files; empty environment values behave as unset, environment credentials (and their session
token) win over a profile, and an explicitly selected missing profile fails when the vault
opens. Bucket, region, endpoint and profile values are validated then too, so a malformed
endpoint is a config error rather than a later panic. Empty directories are stored as a hidden
zero-byte `.nimbus-dir` marker, and modification times, explicit content types and SHA-256
content hashes in object metadata, so sync keeps them. S3 writes perform the listing/HEAD checks
browsing and sync already need, so the credentials also need `ListBucket`/list permission.
See [S3-compatible storage](crates/vault/README.md#s3-compatible-storage-type--s3).

> New in 0.4.0 (unreleased). Until then, clone the repo and build from the checkout: `cargo install --path crates/cli` (or `crates/tui`)

```toml
# vault.toml — backed by another vault
name = "outer-vault"

[origin_config]
type = "vault"
path = "inner.toml"
```

```toml
# vault.toml — another origin's objects, encrypted at rest
name = "notes"

[origin_config]
type = "crypt"
key_file = "notes.key"   # or key_env = "NIMBUS_NOTES_KEY"; losing the key loses the data

[origin_config.inner]    # where the ciphertext is stored: any origin
type = "fs"
root = "/mnt/backup/notes"
```

The key never reaches the inner origin, so a server, bucket or backup disk only holds
ciphertext; names, sizes and modification times stay visible. Content hashes are not exposed
through a crypt origin (the inner hash is of ciphertext), so sync falls back to metadata and
modification times there. See [Encrypted vaults](crates/vault/README.md#encrypted-vaults-type--crypt).

> New in 0.4.0 (unreleased). Until then, clone the repo and build from the checkout: `cargo install --path crates/cli` (or `crates/tui`)

**Relative paths resolve against the directory of the config file that contains them**,
not the current directory, so a config means the same thing wherever nimbus starts
(`inner.toml` above is the file next to `vault.toml`). Absolute paths are used as they
are, and `~` is not expanded. The fields this covers:

- in a vault config: the `fs` `root`, the `vault` `path`, for `http` the auth
  `token_file` and the tls `ca_file`, for `s3` the tls `ca_file`, and for `crypt` the
  `key_file` (its inner origin's paths resolve against the same directory);
- in `cli_config.toml`: `local_vault_path`;
- in `daemon_config.toml`: `vaults_path`, `[tls]` `cert_file` and `key_file`, the
  `[auth]` `token_file` (including each `[[auth.users]]` `token_file`), and each
  `[[jobs]]` `remote`.

Command-line flags (`--vaults`, `--tls-cert`, `--tls-key`, `--config`) stay relative to
the current directory, like any flag. A `command` origin's `extras` are plain strings that
nimbus doesn't interpret, so point them at the config's directory with the
`{config_dir}` placeholder (`root = "{config_dir}/data"`); see
[Command templating](crates/vault/README.md#command-templating). `new <config>` stores the
config's absolute path, so a registered vault opens from any directory.

> New in 0.4.0 (unreleased): before it, relative paths resolved against the current directory, so an existing config that relied on that now means something else; make those paths absolute or relative to the config file. For a vault registered with a relative config path, run `new <config>` again from the directory you originally registered it from (or `forget <vault>` first if the file moved or you're elsewhere). Until then, clone the repo and build from the checkout: `cargo install --path crates/cli` (or `crates/tui`)

```rust
use nimbus_vault::vault::Vault;

let vault = Vault::new("vault.toml".into())?;
let root = vault.find("/".into()).await?;
let children = vault.list(root).await?;
```

## CLI

`nimbus-cli` manages a set of named vaults plus a special local vault (your own
filesystem, named `LOCAL`), and moves objects between them. Give it a command and it
runs that one command and exits; give it nothing and it opens an interactive REPL:

```bash
cargo install nimbus-cli   # then:
nimbus-cli ls              # runs one command, exits with its status
nimbus-cli                 # opens the REPL
```

Either way the session — the registry of vaults, the selected vault, and the
directory you were in — is saved on the way out and restored on the next run, so a
`nimbus-cli cd docs` followed by a `nimbus-cli ls` behaves like a shell.

The REPL's prompt carries your position (`nimbus />>`, `nimbus my-vault/docs>>`);
it's written `nimbus>` below for brevity:

```
nimbus> ls                                   # list the current vault's cwd, or all known vaults if none selected
nimbus> vaults                               # list all known vaults
nimbus> select <VAULT>                       # make <VAULT> the current vault
nimbus> new <CONFIG_PATH>                    # register a vault from its TOML config file
nimbus> new                                  # launch an interactive wizard to build and register one
nimbus> forget <VAULT>                       # stop tracking a vault (its config and data are untouched)
nimbus> cd <PATH>                            # change directory inside the current vault
nimbus> put <PATH> [VAULT] [DEST]            # copy a real filesystem path into a vault
nimbus> get <PATH> [VAULT] [DEST]            # copy an object out to the local vault
nimbus> mkdir <PATH> [VAULT]                 # create a directory
nimbus> touch <PATH> [VAULT]                 # create an empty file
nimbus> rename <PATH> <NEW_NAME> [VAULT]     # rename in place (a name, not a path)
nimbus> cp <PATH> <DESTINATION> [VAULT] [--force]  # copy, within or across vaults
nimbus> mv <PATH> <DESTINATION> [VAULT] [--force]  # move, within or across vaults
nimbus> delete <PATH> [VAULT] [--force]      # delete an object
nimbus> push [VAULT] [--force]               # sync the local vault out to a vault
nimbus> pull [VAULT] [--force]               # sync a vault into the local vault
nimbus> keygen <PATH>                        # write a new key for a crypt vault
nimbus> decrypt <IN> <OUT> --key-file <KEY>  # recover one encrypted file, no vault needed
nimbus> exit                                 # save session state and quit
```

Nothing is overwritten silently. `cp`/`mv`/`put`/`get` refuse an existing destination
without `--force`. `push`/`pull` treat files with equal content hashes as unchanged even
when their timestamps differ, copy files whose content differs (even if size and mtime
match), and report (rather than overwrite) files that are newer at the destination unless
forced. Every overwrite of a file is atomic.

`cp` and `mv` also refuse a destination that is the source itself or lies inside it,
including when separate filesystem vaults or symlinked paths point at the same tree, or
when S3-compatible vaults name overlapping key prefixes in one bucket.
On filesystems with native no-replace rename, a move without `--force` refuses a file
that another writer creates after the destination was checked. When a move falls back to
copying (across vaults or on an origin without native rename), it removes only the files it
copied. Each child file is read fresh with `get` immediately before it is copied (a folder copy
costs one extra `get` per file), so a file edited after its folder was listed is copied with its
fresh bytes and metadata and its source is removed. Files added to the source after the listing,
or edited after they were re-read, stay there and the move reports that the original was only
partly removed. A
listed file that became a folder fails the copy naming its path before it is placed. Edits are
recognised from the origin's size, modification time or content hash, so on an origin whose
`get`/`list` carry none of those an edited file still looks unchanged and is removed.

`cp` and `mv` accept `vault:path` specs: bare paths are relative to the current
directory, a leading `/` is absolute within the current vault, and a `vault:` prefix
addresses another vault from its root. That prefix is what makes `cp`/`mv` cross
vaults — including between different origin types — and what distinguishes a vault
from a directory of the same name:

```
nimbus> cp notes.txt backup:/inbox           # into a directory, keeping the name
nimbus> cp notes.txt backup:/inbox/copy.txt  # under a new name
```

See [`crates/cli/README.md`](crates/cli/README.md) for the full command reference,
the local-vault security boundary, and session persistence — the REPL logic itself
(the `App` type) lives in [`nimbus-core`](crates/core/README.md), so `nimbus-cli` is
a fairly thin binary over it. `nimbus new` with no path launches an interactive
vault-builder wizard from [`nimbus-creator`](crates/creator/README.md).

## Serving vaults over HTTP

`nimbus-daemon` serves a directory of vault configs over HTTP or HTTPS, which is what the
`http` origin was waiting for: one machine holds the data, the rest mount it as a
vault and use the same `ls`/`get`/`put`/`push`/`pull` they'd use on a local folder.
`[[jobs]]` entries in its config can also run `push` or `pull` on a cron schedule.

> New in 0.4.0 (unreleased). Until then, clone the repo and build from the checkout: `cargo install --path crates/daemon`

```bash
cargo install nimbus-daemon   # then:
nimbus-daemon --vaults ./vaults --bind 127.0.0.1:8080
```

Settings come from flags, then `~/.config/.nimbus/daemon_config.toml`, then the
defaults, in that order. The first run writes that file with the defaults in it, so
there's something to edit rather than a page of docs to consult:

```toml
vaults_path = "/srv/nimbus/vaults"   # required (or --vaults)
bind = "127.0.0.1:8080"              # default: loopback, never 0.0.0.0
read_only = false                    # refuse writes from the HTTP API

[auth]                               # default: no authentication
type = "bearer"                      # or type = "users" with [[auth.users]] (name + one token source)
name = "alice"                       # optional; default "bearer"
token_file = "/etc/nimbus/token"     # private on Unix; or token_env = "NIMBUS_TOKEN", or inline token

[access]                             # optional: per-identity vault grants
alice = ["photos"]                   # absent [access] = every identity sees every vault

[tls]                                # optional: serve HTTPS
cert_file = "/etc/nimbus/cert.pem"   # PEM chain, leaf first
key_file  = "/etc/nimbus/key.pem"

[[jobs]]                             # optional: periodic push/pull
name = "nightly-photos"
vault = "photos"                     # a vault this daemon serves
remote = "/etc/nimbus/backup-origin.toml"
direction = "push"                   # or "pull"
schedule = "0 3 * * *"               # 5-field cron, host local time
force = false
```

Every `*.toml` under `vaults_path` is opened as a vault and addressed by the `name`
inside it, at `/v/<name>/…`. The routes mirror the URL templates `OriginHTTP`
uses (plus an optional `/rename/{id}` for native moves), so a client only points
`base_url` at `http://host:8080/v/<name>` (or `https://…` when the daemon serves
TLS, with `[origin_config.tls]` if its certificate is private) and fills in the
default paths — the `http` example above is a complete client config for one.
`send` also accepts an optional `x-nimbus-content-hash` header (SHA-256, 64 hex
characters) so a push carries the source's content hash through the daemon; a
malformed value is a `400` and an absent one clears any stored hash.

With no `[[jobs]]` it syncs nothing on its own; with them it runs scheduled
`push`/`pull` even when `read_only` is set (which only refuses HTTP writes),
surfaces conflicts without auto-resolving them, retries a failing sync up to three
attempts with backoff, skips overlapping runs, and reports each job's state and
last report at `GET /jobs` (behind auth and filtered by `[access]`). A backward clock
change makes the scheduler wait again for the scheduled time rather than fire early, while
a forward jump or waking from suspend catches up with at most one run within about 30 s
and resumes at the next scheduled time.
With an `[access]`
table (available with any auth scheme, including named `type = "users"` identities), each
caller sees only its granted vaults: `GET /v` is filtered, `GET /jobs` omits jobs for other
vaults, and an ungranted vault answers `403`; without `[access]` every identity sees every
vault. Identity names are matched case-sensitively, and names that differ only in case are
refused as duplicates (they would share one directory on Windows or macOS). Named users
must also have distinct tokens; an ambiguous token stops startup without exposing its value.
It can serve HTTPS
itself through `[tls]` (or
`--tls-cert`/`--tls-key`), refuses a bearer token over plain HTTP on a non-loopback
address, and can still sit behind a reverse proxy instead; see
[TLS](crates/daemon/README.md#tls) and
[Scheduled jobs](crates/daemon/README.md#scheduled-jobs). See
[`crates/daemon/README.md`](crates/daemon/README.md) for the full API, the
authentication and per-vault access model, and how ids are validated at the boundary.

> New in 0.4.0 (unreleased): named `[auth]` identities (`type = "users"`, optional `name` on
> `bearer`) and the `[access]` per-identity vault table. Until then, clone the repo and build
> from the checkout: `cargo install --path crates/daemon`

## Configuration locations

Every binary shares the same layout, all derived from `nimbus_vault::config_home()`
(`.nimbus` under the platform config dir, so `$XDG_CONFIG_HOME` is respected):

| Path | What |
|------|------|
| `<config>/.nimbus/cli_config.toml` | `default_local_vault`, `local_vault_path` |
| `<config>/.nimbus/daemon_config.toml` | `vaults_path`, `bind`, `read_only`, `allow_insecure_http`, `[auth]` (`token`/`token_env`/`token_file`, optional `name`, or `type = "users"` with `[[auth.users]]`), `[access]` (per-identity vault grants), `[tls]`, `[[jobs]]` |
| `<config>/.nimbus/vaults/<name>.toml` | where the creator wizard saves new vault configs |
| a crypt vault's key file | wherever its `key_file` says (relative to the vault config); `nimbus-cli keygen <path>`, the creator wizard or nimbus-gui's **Tools → New Key…** writes one `0600` (on Unix). Keep it private and backed up: losing it loses the data |
| `<state>/nimbus/session.toml` | the registry of `name → config path` (absolute), plus the vault and directory the last session ended in. `<state>` is `$XDG_STATE_HOME` or `~/.local/state` on Linux, `~/Library/Application Support` on macOS, and `%LOCALAPPDATA%` on Windows. Never the temp directory: with no such directory nimbus refuses to start rather than keep a session the system may delete. On macOS and Windows only (the systems where older versions used it), a session file left in the temp directory (`<temp>/nimbus/session.toml`) is moved over once. On macOS only if it is a regular file you own that no one else can write, in a directory that is the same (anything else is left alone with a warning); Windows's temp directory is per-user. If both exist, the new one wins and the old one is left alone |
| `<state>/nimbus/gui-layout.json` | Desktop window layout, including panel positions and the folder and view in each browser tab. |
| `<state>/nimbus/users/<identity>/` | A server built on `nimbus_core::session_manager::SessionManager` keeps one single-user session per identity here: `<identity>/session.toml` and its private `LOCAL` root `<identity>/local`. Never the server process's `$HOME`. |

A vault config can live anywhere — `new <path>` registers it from wherever it is.
The `vaults/` directory is just the wizard's default, so created vaults stay
together and can be found again.

## Writing a custom origin: `OriginCommand`

`OriginCommand` is the escape hatch for anything that isn't a plain filesystem or
HTTP API: it shells out to a user-configured command per operation. `list`/`get`
expect the command's stdout to be JSON matching the `Object` schema; `fetch`
streams stdout as the payload; `send` streams the payload to the command's stdin;
`put` runs `put_cmd` and then re-`get`s `"{destination}/{name}"` to return the
stored `Object` (it does not rename the object you passed in).

Every template gets `{id}` plus any `extras` you define. `put_cmd`/`send_cmd`
additionally get `{name}`, `{size}`, `{content_type}`, `{modified}`, `{kind}`
(`leaf` or `branch` — without it a `put_cmd` can't tell whether to create a file or
a directory), and `{destination}`, the parent id, refreshed on every call.

`extra_vars` lives behind an internal `futures::lock::Mutex` so `put` can record
`destination` there without needing `&mut self`; it's scoped to just that
read-modify-write, since holding it any longer would deadlock against `put`'s own
follow-up `get` call (which locks the same mutex).

```toml
# origin.toml — no vault needed, just an origin
type = "command"
list_cmd   = "my-helper list {root} {id}"
fetch_cmd  = "cat {root}/{id}"
get_cmd    = "my-helper get {root} {id}"
put_cmd    = "my-helper put {root} {destination} {name} {kind}"
send_cmd   = "tee {root}/{id}"
delete_cmd = "rm -rf {root}/{id}"

[extras]
root = "/srv/data"
```

Working reference implementations of exactly this — plus an HTTP origin — live in
[`crates/cli/test/`](crates/cli/test/README.md): `command/cmd-vault.sh` turns a real
directory into a `command` origin, and `http/server.py` serves one over HTTP using
nothing but the Python standard library.

```rust
use nimbus_vault::config::OriginConfig;

// builds just the Origin, without a name/root_id/Vault wrapper —
// useful for tooling that talks to an origin directly, or as the
// `remote` argument to Vault::pull/Vault::push.
let origin = OriginConfig::from_file("origin.toml".into())?;
```

`OriginConfig::build` takes `self` by value rather than `&self`, so building an
origin moves each variant's fields (command strings, URLs, the filesystem root,
...) straight into the `Origin` it constructs instead of cloning them — `build`
consumes the config, it doesn't just read it.

Any program that can read arguments, print JSON, and read/write stdio can be an
origin — a database CLI, a `curl` wrapper, a custom binary, anything.

## Using a vault as an origin

`OriginVault` wraps an `Arc<Vault>` and implements `Origin` by forwarding calls
to the wrapped vault (with `get` using the wrapped vault's `get_fresh`, so origin
metadata is always current rather than a cached listing entry). That means one
`Vault` can act as the `remote` for another vault's `push`/`pull`, so two vaults
can sync directly with each other:

```rust
use nimbus_vault::origin::vault::OriginVault;

let dest_vault = Arc::new(Vault::new("dest.toml".into())?);
let dest_as_origin = OriginVault::new(dest_vault);

source_vault.push(&root_id, &dest_as_origin).await?;
```

It's also reachable declaratively, by pointing an `origin_config` at another
vault's own config file:

```toml
# outer.toml
name = "outer-vault"

[origin_config]
type = "vault"
path = "inner.toml"
```

Building `outer.toml` opens `inner.toml` as a full `Vault` (via `Vault::new`) and
wraps it in an `OriginVault`, so any error opening the inner vault (missing file,
invalid TOML, bad origin config) propagates straight out of the outer build.

## Syncing between origins

`Vault::pull(id, remote)` / `Vault::push(id, remote)` recursively sync the subtree
at `id` between the vault's own origin and any other `&dyn Origin` — a plain
origin, or another `Vault` wrapped in `OriginVault`. They use `Object::compare`
to copy only what's missing or newer on the source side, skip identical files, and
report (not overwrite) files that are newer at the destination unless
`SyncOptions { force: true }` is passed. When both sides carry a SHA-256
`Metadata::content_hash`, equal hashes mean the same file even if mtime/size differ;
different hashes fall through to the mtime rule, so a content change that kept size
and mtime is still copied or reported as a conflict. If either side has no hash,
the previous metadata-only comparison applies. Before deciding on or copying a source
file that is not already identical, sync re-reads it with `get` and combines that
with the listing (`Object::refreshed`), so an edit made after its folder was listed
is copied with fresh metadata and a stale-looking destination conflict is
re-evaluated; unchanged files cost no extra request and every other source file
costs one extra `get` per sync. Copies keep the source's modification time and
content hash, so a second run transfers nothing. Both return a `SyncReport`. When an
object needs copying, they `put` it and then `send` its payload to whatever
`Object` `put` returned, not the pre-`put` object — see the `put` contract above.
Copying a file that was missing at the destination records the
placeholder `put` created; if `send` fails, that placeholder is removed only while it is
still an untouched empty leaf, so a retry copies instead of conflicting on an empty
newer destination. Existing destination files and placeholders another writer changed
are left alone. For example:

```rust
// bring the vault's local origin up to date with `remote`
vault.pull(&root_id, remote.as_ref()).await?;

// push the vault's local subtree out to `remote`
vault.push(&root_id, remote.as_ref()).await?;
```

## Development

```bash
cargo +1.100.1 test --workspace
cargo +1.100.1 clippy --workspace --all-targets
cargo +1.88.0 check --workspace --exclude nimbus-gui --locked --all-targets --all-features
```

The GUI needs Rust 1.100; the rest of the workspace keeps its Rust 1.88 minimum. CI (on pull
requests and pushes to main, master and develop) builds and tests the GUI on Linux, macOS and
Windows with Rust 1.100.1, and checks the non-GUI crates on Rust 1.88. The Windows and macOS
jobs also build and check their packages (`.msi` and `.dmg`).

[`crates/cli/test/`](crates/cli/test/README.md) holds a hand-run vault config for each of
several origin types — `fs`, `http` (served by a stdlib Python reference origin), `command`
(a POSIX-sh reference origin), a vault wrapping another vault, and an encrypted `crypt`
vault with a committed test-only key (the `s3` origin is exercised in `nimbus-vault`'s tests
against an in-memory store and a fake HTTP S3 server, since it needs a bucket or a mock) —
so features can be exercised against something other than a plain filesystem.

Their paths are relative to each config file (see [The model](#the-model)), so they work
from any directory. Point `XDG_STATE_HOME` at a scratch directory first and your real
vault registry is left alone:

```bash
export XDG_STATE_HOME=$(mktemp -d)
cargo run -p nimbus-cli
nimbus />> new crates/cli/test/fs/fs.toml
```

`cargo +1.100.1 run -p nimbus-gui` in the same shell then shows the vaults registered there.

See that README for the per-origin walkthrough.

## Design principles

- **Lazy loading** — `Object` only ever holds metadata; content is fetched on
  demand via `fetch`, so listing a huge tree doesn't pull its contents into memory.
- **Streaming, not buffering** — `fetch`/`send` move payloads as a `ByteStream` of
  chunks, never as one big in-memory blob.
- **Origin-agnostic sync** — `pull`/`push` are written entirely against the
  `Origin` trait, so the same sync logic works between any two backends: disk,
  HTTP, S3, shell command, another vault, an encrypted one, or a mix of the six.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option. All seven crates declare the same
`MIT OR Apache-2.0`, and each carries its own copy of both texts so a crate stays
correctly licensed once it's unpacked from crates.io on its own.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this project by you, as defined in the Apache-2.0 license,
shall be dual licensed as above, without any additional terms or conditions.
