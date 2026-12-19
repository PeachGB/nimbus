# README pictures

The files in [`pictures/`](..) are made by the scripts in this folder, never by hand, so
they can't show anyone's desktop or files. Everything in `demo/` and `gui/` is invented.
You need Docker and Python 3.9 or newer.

## Terminal pictures

`capture_terminal.py` makes the three `nimbus-tui-*.png` files. The recorder is
[VHS](https://github.com/charmbracelet/vhs), in an image pinned by digest (3 GB on disk).

From the repository root on Linux, build the two programs in a container, so that they run
in the recorder's one:

```sh
mkdir -p target/capture/bin
docker run --rm --user "$(id -u):$(id -g)" -v "$PWD":/src -w /src -e HOME=/tmp \
  -e CARGO_HOME=/src/target/capture/cargo -e CARGO_TARGET_DIR=/src/target/capture/build \
  rust:1.88-bookworm cargo build --release --locked -p nimbus-tui -p nimbus-cli
cp target/capture/build/release/nimbus-{tui,cli} target/capture/bin/
```

Then take the pictures:

```sh
python3 pictures/capture/capture_terminal.py --tapes pictures/capture/tapes \
  --demo pictures/capture/demo --bin target/capture/bin --out pictures
```

| Picture | Tape |
|---------|------|
| `nimbus-tui-vaults.png` | `tapes/vaults.tape` |
| `nimbus-tui-cmd-vault.png` | `tapes/cmd-vault.tape` |
| `nimbus-tui-local.png` | `tapes/local.tape` |

## Desktop pictures

`capture_gui.py` makes the two `nimbus-gui-*.png` files. It opens the real `nimbus-gui` on
a virtual screen in a container, drawn by Mesa's software Vulkan driver, so it needs no GPU
and never touches your desktop. The two images come from `gui/Dockerfile` and take about
3 GB on disk; the build output takes another 2 GB under `target/`.

```sh
docker build --target build -t nimbus-gui-build pictures/capture/gui
docker build --target display -t nimbus-gui-display pictures/capture/gui
mkdir -p target/capture/bin-gui target/capture/cargo target/capture/build-gui
docker run --rm --user "$(id -u):$(id -g)" -v "$PWD":/src -w /src -e HOME=/tmp \
  -e CARGO_HOME=/src/target/capture/cargo -e CARGO_TARGET_DIR=/src/target/capture/build-gui \
  -e CARGO_PROFILE_RELEASE_LTO=off -e CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 \
  nimbus-gui-build cargo build --release --locked -p nimbus-gui -p nimbus-cli
cp target/capture/build-gui/release/nimbus-{gui,cli} target/capture/bin-gui/
python3 pictures/capture/capture_gui.py --bin target/capture/bin-gui --out pictures
```

Turning LTO off only makes the build faster and lighter on memory. Add
`-e CARGO_BUILD_JOBS=4` if the machine is short of it.

| Picture | Window layout |
|---------|---------------|
| `nimbus-gui-split.png` | `gui/layouts/split.json` |
| `nimbus-gui-sync.png` | `gui/layouts/sync.json` |

The layouts are in the format of the app's own `gui-layout.json`. `gui/setup.sh` adds
a few drawn images and a file that differs between two vaults to `demo/`, and
`gui/scene.sh` has the clicks. A click that changes nothing stops the script, which is
what to expect after moving a button.

## Both

Keep the file names: the published crates.io pages load them from `main`.

Two runs give identical files, so `git status` shows a picture only when the program's
screen really changed. Look at each changed picture before committing it.
