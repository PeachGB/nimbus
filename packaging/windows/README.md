# Windows packaging

> New in 0.4.0 (unreleased). Until then, build the package from a checkout: `packaging/windows/build.ps1`

`build.ps1` builds the unsigned x64 `nimbus-gui` `.msi` with WiX Toolset 3.14.1.
`nimbus-gui.wxs` is the WiX source and `nimbus-gui.ico` is the application icon used for the
Start Menu shortcut and Add/Remove Programs; the icon is generated from
`packaging/linux/icons/nimbus-gui.svg`.

```powershell
.\packaging\windows\build.ps1
```

If PowerShell's execution policy blocks local scripts, run it with
`powershell -ExecutionPolicy Bypass -File .\packaging\windows\build.ps1` (or `pwsh` instead
of `powershell`).

The options are `-SkipBuild`, `-Binary`, `-TargetDir`, `-OutDir` and `-Help`; see
`.\packaging\windows\build.ps1 -Help`. The artifact is
`dist\windows\nimbus-gui-<version>-x64.msi` (gitignored). The script must be run on Windows
(it fails clearly on other hosts; use `packaging/linux/build.sh` on Linux). Building needs
Rust 1.100.1, the Windows SDK with `fxc.exe`, PowerShell 5.1 or newer, and network access on
the first run for the pinned WiX download. WiX is cached under `%NIMBUS_PACKAGING_CACHE%` or
`%LOCALAPPDATA%\nimbus-packaging` and checked against its SHA-256; it is MS-RL licensed and
used only at build time.

The installer is per-machine: it places `nimbus-gui.exe` and both licence files under
`%ProgramFiles%\Nimbus`, adds a Start Menu folder **Nimbus** with a shortcut named **Nimbus** (no
desktop shortcut) and an Add/Remove Programs entry, and is unsigned. See [the GUI guide](../../crates/gui/README.md#windows-packages)
for install and uninstall commands and limits.
