# nimbus-gui

A desktop file manager for nimbus vaults. Open a vault in one tab and keep another
folder beside it. Each tab has its own location, view and selection.

> New in 0.4.0 (unreleased). Until then, build from a checkout: `cargo install --path crates/gui`

![The LOCAL and fs-photos vaults open side by side, with a picture previewed in Details](https://raw.githubusercontent.com/PeachGB/nimbus/main/pictures/nimbus-gui-split.png)

## Building and testing

The GUI needs Rust 1.100 or newer. Build and install it from the workspace or run
it directly from the checkout.

```sh
cargo +1.100.1 install --path crates/gui --locked
cargo +1.100.1 run -p nimbus-gui
```

On Linux, build with `pkg-config` and the fontconfig, FreeType and XKB development
packages installed (on Ubuntu/Debian:
`sudo apt install pkg-config libfontconfig1-dev libfreetype-dev libxkbcommon-dev libxkbcommon-x11-dev`).
On macOS the workspace enables gpui's `runtime_shaders` feature, so its Metal shaders
are compiled when the app starts and building does not need a separately downloaded
Xcode Metal toolchain. On Windows gpui compiles its Direct3D 11 shaders with `fxc.exe`
from the Windows SDK.

The tests run headless on gpui's test platform and need neither a display server nor a
GPU. On Linux a few also start the real platform in child processes, with displays that
don't exist, to check the startup error:

```sh
cargo +1.100.1 test -p nimbus-gui --locked
```

CI (on pull requests and pushes to main, master and develop) builds and tests the GUI on
Linux, macOS and Windows with Rust 1.100.1, and checks the other crates (which share the
workspace's Rust 1.88 MSRV) with
`cargo check --workspace --exclude nimbus-gui --locked --all-targets --all-features`.

## Opening a folder at startup

`nimbus-gui` takes an optional folder argument. With none, it behaves as before and restores
your session. With one, it opens that folder in the `LOCAL` vault instead, which is what the
desktop entry does when you open Nimbus on a folder (`Exec=nimbus-gui %F`):

```sh
nimbus-gui ~/Documents
```

Only the first argument is used; any extra arguments are ignored and a note says so in
Transfers & activity. The folder must exist, be a directory and lie inside the `LOCAL` vault
root (your home directory by default; symlinks are followed). If it doesn't, Nimbus keeps the
restored session and records a plain-language failure in Transfers & activity instead of
crashing or opening something else.

## Linux packages

> New in 0.4.0 (unreleased). Until then, build the packages from a checkout: `packaging/linux/build.sh`

`packaging/linux/build.sh` builds the release binary with Rust 1.100.1 and packages it as a
Debian `.deb` and an AppImage. Run it from the repository root or anywhere else; it finds the
repository from its own location. The build needs the same Linux development packages as a
source build above, plus `ar`, `tar`, `xz`, `readelf`, `md5sum`, `sha256sum`, `file`, `paste`,
`du`, `cmp`, `desktop-file-validate` and `curl`. `dpkg-deb` and FUSE are not required to build.
On the first AppImage build the script downloads the
official appimagetool 1.9.1 and type2 runtime 20251108 into
`${NIMBUS_PACKAGING_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/nimbus-packaging}` and checks
their pinned SHA-256 hashes; later builds reuse the cache.

```sh
packaging/linux/build.sh                 # build the binary, .deb and AppImage
packaging/linux/build.sh --only deb      # just the .deb (or --only appimage)
packaging/linux/build.sh --skip-build    # reuse target/release/nimbus-gui
packaging/linux/build.sh --binary ./nimbus-gui --out-dir /tmp/out
CARGO_TARGET_DIR=/big/target packaging/linux/build.sh
```

Artifacts are written to `dist/linux/` (gitignored):

- `nimbus-gui_<version>_<deb-arch>.deb`
- `nimbus-gui-<version>-<appimage-arch>.AppImage`

The script prints each artifact's absolute path, size and SHA-256 and checks the packages it
built. Note that the version comes from the workspace `Cargo.toml`; packaging does not bump
it.

Install the `.deb` with `sudo apt install ./dist/linux/nimbus-gui_*_amd64.deb` (or
`sudo dpkg -i` followed by `sudo apt -f install`). It installs `/usr/bin/nimbus-gui`, the
desktop entry in `/usr/share/applications/nimbus-gui.desktop`, the SVG and PNG icons under
`/usr/share/icons/hicolor/`, and `copyright` under `/usr/share/doc/nimbus-gui/`. The desktop
entry uses `Categories=System;FileTools;FileManager;`, registers `MimeType=inode/directory;`
and launches `nimbus-gui %F`, so the application menu shows Nimbus and opening a folder with
it passes that folder to the startup argument above. Right-clicking the AppImage and choosing
Run, or executing
`./dist/linux/nimbus-gui-<version>-x86_64.AppImage [folder]` in a terminal, works without
installing. Running an AppImage normally needs FUSE 2 (`libfuse2` and `fusermount` on
Debian/Ubuntu) so the type2 runtime can mount it; without FUSE, add
`--appimage-extract-and-run` (or set `APPIMAGE_EXTRACT_AND_RUN=1`) to extract into a temporary
directory and run without mounting.

Packaging details and limits:

- The packages are **unsigned**. The `.deb` is assembled with `ar`, `tar` and `xz` rather than
  `dpkg-deb`, and both packages are built for the host architecture (`uname -m`). Depends is
  derived from the binary's linked libraries (`libc6`, including glibc's loader sonames such as
  `ld-linux-x86-64.so.2`, `ld-linux-aarch64.so.1` and `ld-linux-armhf.so.3`; `libgcc-s1`,
  `libxcb1`, `libxkbcommon0`, `libxkbcommon-x11-0`); it carries no glibc version floor, so a
  package is built against the build machine's glibc and should be built on the oldest distro
  you intend to support. `Recommends` suggests `xdg-desktop-portal` and Mesa Vulkan/GL.
- The AppImage does not bundle those system libraries or glibc; it expects them on the
  desktop, along with a Vulkan or GL driver. Running it normally also needs FUSE 2
  (`libfuse2` and `fusermount` on Debian/Ubuntu); without FUSE use `--appimage-extract-and-run`
  or `APPIMAGE_EXTRACT_AND_RUN=1`. Its AppDir contains `AppRun`, the desktop entry,
  `nimbus-gui.svg`/`nimbus-gui.png`/`.DirIcon` and the same `/usr` tree as the `.deb`.
- Only `inode/directory` is declared: the app opens directories in the `LOCAL` vault from a
  folder argument, but it does not register a MIME type for `vault.toml` files.
- A folder argument outside the `LOCAL` root, a file, or a missing path never replaces the
  restored session; it produces a notice in Transfers & activity instead.

## Windows packages

> New in 0.4.0 (unreleased). Until then, build the package from a checkout: `packaging/windows/build.ps1`

`packaging/windows/build.ps1` builds the release binary with Rust 1.100.1 and packages it as
an unsigned x64 Windows Installer package (`.msi`) with WiX Toolset 3.14.1. Run it from
PowerShell in the repository root or anywhere else; it finds the repository from its own
location. Building needs Windows 10 or 11, Rust 1.100.1, the Windows SDK with `fxc.exe` (the
same requirement as a source build above; set `GPUI_FXC_PATH` to its full path if gpui cannot
find it), and PowerShell 5.1 or newer. On the first build the script downloads the official
WiX Toolset 3.14.1 binaries into
`%NIMBUS_PACKAGING_CACHE%` or `%LOCALAPPDATA%\nimbus-packaging` and checks their pinned
SHA-256 hash; later builds reuse the cache. WiX is MS-RL licensed and used only at build time,
not bundled in the installer.

```powershell
.\packaging\windows\build.ps1                 # build the binary and .msi
.\packaging\windows\build.ps1 -SkipBuild      # reuse target\release\nimbus-gui.exe
.\packaging\windows\build.ps1 -Binary .\nimbus-gui.exe -OutDir C:\out
$env:CARGO_TARGET_DIR = 'D:\big\target'; .\packaging\windows\build.ps1
```

If PowerShell's execution policy blocks local scripts, run the script with
`powershell -ExecutionPolicy Bypass -File .\packaging\windows\build.ps1` or
`pwsh -ExecutionPolicy Bypass -File .\packaging\windows\build.ps1`.

The artifact is written to `dist/windows/` (gitignored):

- `nimbus-gui-<version>-x64.msi`

The script prints the artifact's absolute path, size and SHA-256 and checks the MSI's
properties, files, shortcut, icon and embedded cabinet. Note that the version comes from the
workspace `Cargo.toml`; packaging does not bump it.

Install the MSI per-machine (Windows asks for administrator rights) with:

```powershell
msiexec /i .\dist\windows\nimbus-gui-<version>-x64.msi
```

It installs `nimbus-gui.exe` and the licence texts (`LICENSE-APACHE` and `LICENSE-MIT`) under
`%ProgramFiles%\Nimbus`, a Start Menu folder **Nimbus** with a shortcut named **Nimbus** for
all users, and an entry in Settings → Apps → Installed apps (name **Nimbus**, version from the
workspace, publisher **PeachGB**, with the app icon and licence note). Installing a newer
version replaces the older one. The Start Menu shortcut runs `nimbus-gui.exe` with no folder
argument so the app restores your session; to open a folder directly, run
`"%ProgramFiles%\Nimbus\nimbus-gui.exe" "%USERPROFILE%\Documents"` (a folder inside your home
directory, which is the `LOCAL` vault root by default; a folder outside it records a notice in
Transfers & activity instead). The installer does not create a desktop shortcut, register file
associations or add an "open folder with Nimbus" shell action.

Uninstall from Settings → Apps → Installed apps, or with:

```powershell
msiexec /x .\dist\windows\nimbus-gui-<version>-x64.msi
```

Packaging details and limits:

- The `.msi` is **unsigned**. Windows SmartScreen may show "Windows protected your PC" when
  you run it from a download; choose **More info** and **Run anyway**, or build it yourself.
  Signing is the owner's release step (for example
  `signtool sign /fd SHA256 nimbus-gui-<version>-x64.msi` with a certificate); the build
  script does not sign.
- Only x64 is supported; the script rejects a binary that is not an x64 PE executable.
- The installer is per-machine. It installs for every user and needs administrator rights;
  per-user installation is not offered.
- The app icon is `packaging/windows/nimbus-gui.ico`, generated from
  `packaging/linux/icons/nimbus-gui.svg`; it is used for the Start Menu shortcut and the
  Add/Remove Programs entry. The app does not register a folder association. It is a GUI
  executable, so launching it from the Start Menu, Explorer or a command line does not open a
  console window.

## macOS packages

> New in 0.4.0 (unreleased). Until then, build the package from a checkout: `packaging/macos/build.sh`

`packaging/macos/build.sh` builds the release binary with Rust 1.100.1 and packages it as an
unsigned disk image (`.dmg`) for the host architecture. Run it from the repository root or
anywhere else; it finds the repository from its own location. Building needs macOS and Rust
1.100.1; no Xcode Metal toolchain is needed because the workspace enables gpui's
`runtime_shaders` feature.

```sh
packaging/macos/build.sh                 # build the binary and .dmg
packaging/macos/build.sh --skip-build    # reuse target/release/nimbus-gui
packaging/macos/build.sh --binary ./nimbus-gui --out-dir /tmp/out
CARGO_TARGET_DIR=/big/target packaging/macos/build.sh
```

The artifact is written to `dist/macos/` (gitignored):

- `nimbus-gui-<version>-<arch>.dmg`

where `<arch>` is `aarch64` on Apple Silicon or `x86_64` on Intel. The script prints the
artifact's absolute path, size and SHA-256 and checks the disk image and app bundle it built.
Note that the version comes from the workspace `Cargo.toml`; packaging does not bump it.

Open the disk image (its volume is named **Nimbus**) and drag `Nimbus` to `Applications`; the
image also contains an `Applications` link. Uninstall by moving `Nimbus.app` from
`Applications` to the Trash. Launching Nimbus with no folder argument restores your session.
To open a folder directly, run the bundle's executable with the folder, or launch a fresh
copy with `open`:

```sh
/Applications/Nimbus.app/Contents/MacOS/nimbus-gui ~/Documents
open -na /Applications/Nimbus.app --args ~/Documents
```

The folder must exist, be a directory and lie inside the `LOCAL` vault root (your home
directory by default); anything else leaves the restored session and records a notice in
Transfers & activity, as on the other platforms.

Packaging details and limits:

- The `.dmg` is **unsigned**. A downloaded copy triggers Gatekeeper's "Nimbus cannot be
  opened because the developer cannot be verified" / "unidentified developer" warning;
  right-click the app and choose **Open** (on newer macOS, allow it under System Settings →
  Privacy & Security → Open Anyway), run `xattr -dr com.apple.quarantine /Applications/Nimbus.app`,
  or build it yourself from the checkout, which is not quarantined. Signing and notarization
  are the owner's release step: the default build does not sign (no `codesign` or
  `notarytool` call), and the bundle has no hardened-runtime entitlements configured.

  To produce a signed and notarized release, stage the app without building the unsigned
  image, sign the staged bundle, then create, sign, notarize and staple the image. `--no-dmg`'s
  stage (`<out-dir>/stage`, by default `dist/macos/stage`) is the signing input: it holds
  `Nimbus.app` beside the `Applications` symlink. Run from the repository root:

  ```sh
  packaging/macos/build.sh --no-dmg
  codesign --force --options runtime --sign "Developer ID Application: <name> (<TEAMID>)" dist/macos/stage/Nimbus.app
  hdiutil create -volname Nimbus -srcfolder dist/macos/stage -ov -format UDZO dist/macos/nimbus-gui-<version>-<arch>.dmg
  codesign --force --sign "Developer ID Application: <name> (<TEAMID>)" dist/macos/nimbus-gui-<version>-<arch>.dmg
  xcrun notarytool submit dist/macos/nimbus-gui-<version>-<arch>.dmg --keychain-profile <profile> --wait
  xcrun stapler staple dist/macos/nimbus-gui-<version>-<arch>.dmg
  ```

  Signing the bundle also covers its single executable; `--options runtime` enables the
  hardened runtime on the app, while the `.dmg` is signed without it. The `.dmg` is named
  after the staged version and host architecture (`<version>` from the workspace `Cargo.toml`,
  `<arch>` `aarch64` or `x86_64`).
- Only the host architecture is packaged; the script rejects a binary that is not a Mach-O
  executable for that architecture. The bundle identifier is `io.github.peachgb.nimbus` and
  `LSMinimumSystemVersion` is `12.0`: gpui and wgpu declare no macOS minimum, so 12.0
  (Monterey, the current-Metal and Apple-Silicon baseline) is a conservative choice, not a
  tested floor.
- `Nimbus.app` holds the binary in `Contents/MacOS/nimbus-gui`, the property list in
  `Contents/Info.plist`, the icon in `Contents/Resources/Nimbus.icns` (generated from
  `packaging/linux/icons/nimbus-gui.svg` and the PNG sizes there) and both licence files in
  `Contents/Resources/`.
- The bundle declares no `CFBundleDocumentTypes`, so Finder does not offer Nimbus in **Open
  With** for folders: macOS delivers Finder open requests as Apple events and nimbus-gui does
  not read them yet. A folder reaches the app only as a launch argument as shown above.
- `--no-dmg` stages and checks `Nimbus.app` under `<out-dir>/stage` without creating an image
  and works on other hosts for checking the bundle layout; the stage is the signing input for
  a signed release (see above). The Mach-O and `Info.plist` value checks need macOS, and
  building the `.dmg` itself requires macOS.

## Browsing

The Vaults panel lists the vaults registered with nimbus. Choose a vault, then
double-click a folder to open it. The breadcrumbs take you back to any parent.
Switch between the grid and list views to see files as tiles or scan their metadata.
Select an entry to see its metadata in the Details panel. Files up to 1 MiB may
also show a UTF-8 text preview or a PNG, JPEG, GIF or WebP preview. Images have
a separate limit on decoded size. Refresh reloads the folder that is still opening
when a navigation is in flight. If a folder's listing fails on a restore, on Refresh
or on the reload after a sync, the error replaces the listing and clears the old
entries and selection so file commands cannot act on items that aren't shown.
If a different folder can't be opened, the current listing stays, unless the shown
folder changed while that one was opening (a sync, transfer or registry change):
then the shown folder is reloaded instead. A folder that opens but can't be listed
shows its error instead of entries.

## Working with files

Use **New** to create folders or empty files and to upload files or folders from
your computer. The **Actions** menu and the right-click menu work on the current
selection. Ctrl-click toggles individual items, Shift-click selects a range
and Ctrl+A selects all visible items. Right-clicking a selected item keeps the
selection. Right-clicking another item selects that item.

Use Ctrl+X, Ctrl+C and Ctrl+V to cut, copy and paste. The clipboard works across
tabs and vaults. Choose **Paste Into** when a single folder is selected to paste
directly into it. Copies stay on the clipboard for repeated pastes. A cut keeps
any items that didn't move. Drag items to a folder, another browser tab or a
vault in the sidebar to move them. Hold Ctrl while dropping to copy. Drop files
and folders from your computer to upload them. A move that falls back to copying
(between vaults or on an origin without native rename) removes only the files it
copied. Each file in a folder is re-read just before it is copied (one extra `get`
per file), so an edit made after the folder was listed is copied with its own
modification time and the source file is still removed. Items added to the source
after the listing, or edited after they were re-read, stay there and the move
reports that the original was only partly removed. If a listed file has become a
folder, the copy fails and names its path. Edits are recognised from the origin's
size, modification time or content hash, so on an origin whose `get`/`list` carry
none of those an edited file looks unchanged and is removed. On
macOS use Command for the Ctrl shortcuts and drag modifier.

Press F2 to rename, Delete to confirm permanent deletion, or Enter to open the
selection. A confirmed delete remembers whether the item was a file or a folder, and
refuses if the path changed kind before it runs. Where a filesystem supports native
no-replace rename, renaming or moving
without replacement refuses an occupied destination even if another writer claimed
it after Nimbus checked the folder. Origins without that support still have a race
with concurrent writers. Escape dismisses a menu or dialog or clears the selection. **Download**
asks where to save the selected items, including folder contents. A copy into its
own folder takes a numbered name. For other clashes you can **Keep Both** or
**Skip**, and **Replace** is available for a file landing on another file.
**Apply to All** reuses the choice for the batch where it applies.
On macOS, names written with composed or decomposed Unicode characters also clash
when they are canonically equivalent.

Files open in their default app. On Linux and Windows, right-click a single file
and choose **Open With…** to pick a different app for this open. On Linux this
uses your desktop's app chooser through the OpenURI portal; on Windows it opens the system
**Open With** dialog.
Nimbus watches the local copy and saves changes
back to the vault. If the vault's copy changed too, you can keep both versions,
replace the vault's version, or decide later. **Keep Both** continues saving
changes to the new vault file. Transfers & activity shows progress, failures and
the locations of copies kept on your computer.
Closing Nimbus while files are still being watched keeps the window's temporary
edit directory, even if the last save succeeded. The external editor may still
need those files; Nimbus no longer watches them after exit. Remove the temporary
copies once you have closed the editor and confirmed the changes are in the vault.

## Creating and adding vaults

Choose **New Vault** and enter a name. By default the vault uses a new folder
under `nimbus/vaults/` in your local data directory. **Choose Folder…** uses a
directory you already have and leaves its contents in place. Nimbus saves the
config under `<config>/.nimbus/vaults/`, registers the vault, and opens it.

**Advanced…** configures a filesystem, HTTP, S3-compatible bucket, command or nested vault. To encrypt
it, turn on encryption and save a backup of the displayed key before confirming.
The key file goes in `<config>/.nimbus/keys/`. Switching back to Basic discards
those Advanced choices, including encryption. Turning encryption off never submits a retained
backup; turning it back on shows the same confirmed backup again so it matches any key file
already written, and a changed name keeps that backup. If a key or config write fails, Nimbus
removes the managed storage folder it just created and leaves the form editable so you can
choose another name; a key file it successfully wrote is kept (the error names its path) and
reused if you retry the same draft, and an existing key file is never overwritten or removed.
An existing key file is reused only when it holds the confirmed backup key; a different key
file at the target path is refused. Once a config is
saved and opens, if registration fails the dialog identifies the saved paths so you can fix the
problem and retry; if the saved config itself can't be opened, Nimbus removes the files it just
wrote so you can correct the answer.

Choose **Add Existing…** to register a `vault.toml`. Choosing the same config path again after
editing it reloads the vault under the same name, with its new root. A reload replaces the old
registration: cut or copied items and selections from that vault are cleared, any file still
open in another app is kept as a local copy with its path in Transfers & activity, and browser
tabs showing that vault reload it at its root without bringing hidden tabs forward. The activity
log records “Reloaded …” and reminds you that the old items and selection were cleared. Queued
file actions, previews and syncs planned against the old registration are refused with a notice
that nothing changed instead of acting on the new vault.

Right-click a vault in the sidebar and choose **Forget Vault** to remove its registration. The
files and config stay on disk, and any open tabs on that vault return to My vaults.
Finish current file actions before forgetting a vault. Nimbus keeps any copies
still open in other apps and lists their paths in Transfers & activity. File
actions, open edits, previews and syncs remember the vault registration they
were started against: if the vault is forgotten or replaced before they run,
Nimbus refuses them with a notice that nothing changed instead of acting on a
new vault that later reuses the name. A sync whose vault was forgotten or
replaced is refused and neither side changes. A tab still listing the old vault after a
refresh or an outside change returns to My vaults with a plain notice that the vault was removed
or replaced.

## Keys and recovery

Choose **Tools → New Key…** to write a new encryption key to a new file. The key is
shown once; save a backup of it before confirming. Nimbus writes the file readable
by you only and never replaces an existing key file. Point a crypt vault's
`key_file` at it.

**Tools → Decrypt File…** recovers one stored file straight from its file, with no
vault needed. Choose the encrypted file, where to save the decrypted file, and
either the key file or the name of an environment variable holding the key. Turn
on **Replace an existing output file** to overwrite an existing output; nothing is
written unless the whole file checks out.

## Syncing

The Sync panel lists every registered vault except the local working vault
(`LOCAL`). **Push** copies your local files into that vault; **Pull** copies its
files into the local vault. When some files can't be synced because they're newer
at the destination, Nimbus lists them and offers to overwrite them — it never
overwrites newer files on its own. The destination is the peer vault on a push
and the local working vault on a pull. A sync that leaves conflicts is also
recorded in Transfers & activity. A file/directory mismatch or a link leaving
the vault is always left alone.

![The Sync panel after a push, asking whether to overwrite files that are newer in fs-docs](https://raw.githubusercontent.com/PeachGB/nimbus/main/pictures/nimbus-gui-sync.png)

Here a push copied what `fs-docs` was missing and left `reading-list.txt` alone, because it
is newer there.

## Arranging the window

On first launch, Vaults opens on the left, the browser in the centre and Details
on the right. Transfers & activity and Sync share a dock at the bottom. Transfers &
activity shows the transfer queue and keeps warnings and errors. Sync pushes and
pulls each registered vault against the local working vault.

Drag a panel tab to group it with another panel or split the space between them.
Drag a divider to resize a dock. Use **Move to…** to move the last panel out of a
dock. The **View** menu reopens panels and **Reset layout** restores the first-run
arrangement.

Use Alt+1 through Alt+5 to reopen Vaults, the browser, Details, Transfers & activity,
and Sync. Ctrl+T opens a tab and Ctrl+Backslash splits the browser. On macOS use
Command for the Ctrl shortcuts.

Closing the window waits for queued file actions, including a transfer being
planned or waiting on a collision question, before saving the layout and browser
locations in `gui-layout.json` beside `session.toml`. A first close gives that wait,
the last edit checks and the session save one three-second deadline. If the queue
outlasts it, the window stays open, the queue continues, and Transfers & activity
says to let the file actions finish; starting new work once nothing is pending gives
the next close a fresh wait. Closing again after a failed close retries once for a
second, then exits even if file actions are still running; a second close during the
first wait exits at once. Edits saved in watched files while closing waited get one
more check if time remains. If any edit didn't reach its vault, **Before you go** lists
where its copy is kept before Nimbus exits. The CLI and TUI share the focused browser's location through that
session file. If the GUI can't read its layout, it opens the default arrangement and
records the reason in Transfers & activity.

## Appearance

Choose **View → Theme** for **System**, **Light**, **Dark**, **Nord**, and
**Tokyo Night**. Dark uses cool slate surfaces and soft blue accents inspired by
Nord. System follows your desktop appearance and uses this palette in dark mode.
**Import theme…** accepts a gpui-component JSON palette or palette set. Nimbus
checks its names and colors, copies it into `<config>/.nimbus/themes/`, and applies
the first palette in the file.

The theme choice stays in `gui-layout.json` when you reset the layout or close
the window. If a selected custom palette becomes unavailable, Nimbus uses System
and records a notice in Transfers & activity.

## Trying a sample vault

From the repository root on Linux, run the following in one shell to try the
filesystem sample with a temporary vault registry.

```sh
scratch=$(mktemp -d)
mkdir -p "$scratch/config" "$scratch/data" "$scratch/state" "$scratch/vault"
cp -a crates/cli/test/fs/. "$scratch/vault/"
export XDG_CONFIG_HOME="$scratch/config" XDG_DATA_HOME="$scratch/data" XDG_STATE_HOME="$scratch/state"
cargo +1.100.1 run -p nimbus-cli -- new "$scratch/vault/fs.toml"
cargo +1.100.1 run -p nimbus-gui
```

The sample is copied so file operations can be tried without touching the
checkout. The other [sample vaults](../cli/test/README.md) use the same registry.
Push and pull from the Sync panel, the [CLI](../cli/README.md) or the
[TUI](../tui/README.md).

## Known limits

Transfers run one step at a time; same-user writes are serialised, while navigation,
listing and previews no longer wait behind a running transfer (a slow vault still
takes as long as its own request to answer). There is no transfer cancellation. On Windows,
filesystem vaults refuse device names and reserved characters when creating or renaming
an item. Opening a file on
Windows needs a legal Windows file name for its temporary copy — the default app,
Open With…, editing and the TUI's `r` all make a copy under the object's own name
first — so an object whose name contains `|` cannot be opened on Windows: the copy
fails with a plain error and nothing is launched. The `command` origin needs a POSIX
`sh` on `PATH` (for example Git Bash's). If Nimbus can't start its background workers or
open a window, it shows the reason in a native error dialog on Windows and on stderr
elsewhere, then quits. On Linux, when it can't reach a Wayland or X11 display (or neither
`WAYLAND_DISPLAY` nor `DISPLAY` is set), it prints the reason on stderr and exits with
status 1. The Linux `.deb` and AppImage packages, the Windows `.msi` and the macOS `.dmg`
are not signed, the AppImage needs FUSE 2 unless run with `--appimage-extract-and-run`, and
a startup folder argument only opens directories inside the `LOCAL` vault.

## How it works

gpui draws the window and gpui-component provides the docks. On Linux the `windowing`
module starts gpui headless and requests windowed mode, so an unreachable display prints
the reason on stderr and exits with status 1. Each browser tab owns its navigation state.
The session module runs calls to `nimbus_core::App` on a shared Tokio runtime so that a
remote vault can load while the window responds. Positional calls (navigation, refresh,
saving) take the session lock, while listings, previews, edit checks and transfer steps
go through `nimbus_core::AppHandle`: transfers no longer hold the session lock, so a tab can navigate, list or preview while
a transfer is still running, with no vault logic in the GUI. Same-user writes are
serialised by the handle's write gate. Closing waits within its deadline for the transfer
queue and any plan being prepared or waiting on a collision question to settle, not just
an in-flight write, so a multi-step job between steps isn't abandoned by removing the
window; edits made in watched files during that wait get one more check before closing.
Run `cargo +1.100.1 test -p nimbus-gui --locked` for the browser, layout, session and crypt
tools tests; they run headless.

## License

Available under the [Apache License, Version 2.0](../../LICENSE-APACHE) or the
[MIT license](../../LICENSE-MIT), at your option.
