# macOS packaging

> New in 0.4.0 (unreleased). Until then, build the package from a checkout: `packaging/macos/build.sh`

`build.sh` builds the unsigned `nimbus-gui` disk image (`.dmg`) for the host architecture.
`Info.plist.in` is the app-bundle property list, with `@VERSION@` filled in from the workspace
`Cargo.toml`; `nimbus-gui.icns` is the application icon, generated from
`packaging/linux/icons/nimbus-gui.svg` and the PNG sizes in `packaging/linux/icons/`.

```sh
./packaging/macos/build.sh
```

The options are `--skip-build`, `--binary`, `--target-dir`, `--out-dir`, `--no-dmg` and
`--help`; see `./packaging/macos/build.sh --help`. The artifact is
`dist/macos/nimbus-gui-<version>-<arch>.dmg` (gitignored), where `<arch>` is `aarch64` on
Apple Silicon or `x86_64` on Intel. The script must run on macOS to build the `.dmg` (it
fails clearly on other hosts); `--no-dmg` stages and checks the app bundle under
`<out-dir>/stage` without an image, which lets other hosts check the bundle layout and is
the signing input for a signed release (sign the staged app, then create, sign, notarize and
staple the image; the commands are in the GUI guide). Building needs Rust 1.100.1 and the
macOS command-line tools.

The disk image's volume is named **Nimbus** and contains `Nimbus.app` and an `Applications`
symlink; drag the app to `Applications` to install it. `Nimbus.app` bundles the release binary
in `Contents/MacOS/nimbus-gui`, the property list in `Contents/Info.plist`, the icon in
`Contents/Resources/Nimbus.icns` and both licence files in `Contents/Resources/`. The bundle
identifier is `io.github.peachgb.nimbus`; the minimum system version is macOS 12.0.

The disk image is **unsigned**: the owner chose no Apple Developer ID certificate, as for the
Linux and Windows packages, and the default build does not sign; signing and notarization
stay release steps. A downloaded copy is blocked by Gatekeeper until the user right-clicks the
app and chooses **Open** (or allows it under System Settings → Privacy & Security → Open
Anyway), or runs `xattr -dr com.apple.quarantine /Applications/Nimbus.app`; a local build from
the checkout is not quarantined. See [the GUI guide](../../crates/gui/README.md#macos-packages)
for install, launch and the owner's signing commands.
